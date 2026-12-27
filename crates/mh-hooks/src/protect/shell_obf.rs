//! Inline-script forbidden-CLI detection, obfuscation guards, and PowerShell
//! pipeline target propagation extracted from [`super::shell_vars`] for modularity.

use super::shell_expand::command_index;
use super::shell_guards::token_path_value;
use super::shell_lex::{cmd_stem, expand_home_prefix, Segment};

/// Extract lowercase string/identifier tokens from inline script code
/// (`python -c`, `node -e`, `ruby -e`, `perl -e`, `php -r`), reconstructing
/// `chr(N)`, `String.fromCharCode`, `Buffer.from`, N-chunk `.join`, and concat.
fn script_tokens_lower(code: &str) -> Vec<String> {
    let collapsed = super::shell_deobf::normalize_script_code(code);
    collapsed
        .split(|c: char| {
            matches!(
                c,
                '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '=' | ':'
            ) || c.is_whitespace()
        })
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Detect forbidden CLIs (`sigillum spec-lock init|apply-unlock`, `adsertio defer`,
/// `mem-harness gate waive`, and subagent `legatus` / `mem-harness measure`)
/// inside inline script interpreter code (`python -c`, `node -e`, etc.).
pub(super) fn script_forbidden_cli_reason(code: &str, is_subagent: bool) -> Option<String> {
    let toks = script_tokens_lower(code);
    let has = |w: &str| toks.iter().any(|t| t == w);
    let has_stem = |w: &str| {
        toks.iter().any(|t| {
            let base = t.rsplit(['/', '\\']).next().unwrap_or(t.as_str());
            let stem = base
                .strip_suffix(".exe")
                .or_else(|| base.strip_suffix(".cmd"))
                .or_else(|| base.strip_suffix(".bat"))
                .unwrap_or(base);
            stem == w
        })
    };

    if has_stem("mem-harness") && has("gate") && has("waive") {
        return Some(
            "mem-harness gate waive is person-only and cannot be invoked from an inline script."
                .into(),
        );
    }
    if is_subagent && has_stem("mem-harness") && has("measure") {
        return Some(
            "mem-harness measure is for the lead only and cannot be invoked by a sub-agent.".into(),
        );
    }
    if has_stem("sigillum") && (has("apply-unlock") || (has("spec-lock") && has("init"))) {
        return Some(
            "sigillum spec-lock init/apply-unlock is human-only at an interactive terminal and cannot be run from an inline script.".into(),
        );
    }
    if has_stem("adsertio") && has("defer") {
        return Some(
            "adsertio defer is human-only at an interactive terminal and cannot be run from an inline script.".into(),
        );
    }
    if has_stem("fabrica") && has("provision") {
        return Some(
            "fabrica provision is human-only at an interactive terminal and cannot be run from an inline script.".into(),
        );
    }
    if is_subagent && (has_stem("legatus") || has_stem("legatus-mcp")) {
        return Some("legatus is strictly lead-only and cannot be invoked by a sub-agent.".into());
    }
    None
}

/// Fail closed on dynamic code obfuscation / decode-and-execute patterns inside
/// inline script code (`python -c`, `node -e`, etc.).
pub(super) fn script_obfuscation_reason(code: &str) -> Option<String> {
    let low = code.to_ascii_lowercase();
    const OBF_PATTERNS: &[&str] = &[
        "b64decode",
        "base64.decode",
        "frombase64string",
        "atob(",
        "exec(",
        "eval(",
        "compile(",
        "new function(",
        "codecs.decode",
        "bytes.fromhex",
    ];
    for pat in OBF_PATTERNS {
        if low.contains(pat) {
            return Some(format!(
                "inline script dynamic execution/obfuscation (`{pat}`) is blocked by built-in protection; pass plain readable commands."
            ));
        }
    }
    if low.contains("base64") && (low.contains("buffer.from") || low.contains("decode")) {
        return Some(
            "inline script base64 decoding is blocked by built-in protection; pass plain readable commands.".into(),
        );
    }
    None
}

/// Fail closed on dynamic obfuscation in non-encoded shell segments
/// (`FromBase64String`, `[char]` + `-join`, `base64 -d`, `eval $(...)`).
pub(super) fn shell_obfuscation_reason(seg: &Segment) -> Option<String> {
    if seg.has_ansic_obf {
        return Some(
            "obfuscated or malformed POSIX $'...' ANSI-C escape is blocked by built-in protection; pass plain readable commands.".into(),
        );
    }
    let joined = seg
        .tokens
        .iter()
        .map(|t| t.text.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.contains("frombase64string") {
        return Some(
            "dynamic FromBase64String execution is blocked by built-in protection; pass plain readable commands.".into(),
        );
    }
    if joined.contains("[char]") && (joined.contains("-join") || joined.contains("+")) {
        return Some(
            "obfuscated [char] string construction is blocked by built-in protection; pass plain readable commands.".into(),
        );
    }
    if let Some(ci) = command_index(seg) {
        let stem = cmd_stem(&seg.tokens[ci].text);
        if stem == "eval" && joined.contains('$') {
            return Some(
                "dynamic shell `eval` with variable expansion is blocked by built-in protection."
                    .into(),
            );
        }
        if matches!(stem.as_str(), "base64" | "gbase64")
            && seg.tokens[ci + 1..].iter().any(|t| {
                let s = t.text.trim();
                matches!(s, "-d" | "-D" | "--decode")
                    || (s.starts_with('-')
                        && !s.starts_with("--")
                        && s[1..].starts_with(['d', 'D']))
            })
        {
            return Some(
                "obfuscated `base64 -d` decoding is blocked by built-in protection; pass plain readable commands."
                    .into(),
            );
        }
        if stem == "xxd"
            && seg.tokens[ci + 1..]
                .iter()
                .any(|t| matches!(t.text.trim(), "-r" | "-rp" | "-pr"))
        {
            return Some(
                "obfuscated `xxd -r` decoding is blocked by built-in protection; pass plain readable commands."
                    .into(),
            );
        }
        if stem == "uudecode" {
            return Some(
                "obfuscated `uudecode` decoding is blocked by built-in protection; pass plain readable commands."
                    .into(),
            );
        }
        if stem == "openssl" {
            let rest = &seg.tokens[ci + 1..];
            let sub = rest
                .iter()
                .find(|t| !t.after_redir && !t.after_stdin_redir && !t.text.trim().is_empty())
                .map(|t| t.text.trim().to_ascii_lowercase());
            let has_decode_flag = rest.iter().any(|t| {
                let s = t.text.trim().to_ascii_lowercase();
                matches!(s.as_str(), "-d" | "-decode" | "--decode")
            });
            let mentions_b64 = rest.iter().any(|t| {
                let s = t.text.trim().to_ascii_lowercase();
                matches!(s.as_str(), "base64" | "-base64" | "-a")
            });
            if has_decode_flag && (matches!(sub.as_deref(), Some("base64" | "enc")) || mentions_b64)
            {
                return Some(
                    "obfuscated `openssl` decoding is blocked by built-in protection; pass plain readable commands."
                        .into(),
                );
            }
        }
    }
    None
}

/// How a non-write pipeline stage affects downstream piped path candidates (`C1-RT-9`, `MR2-L-1`).
pub(super) enum PipeStage {
    /// Filter/iterator stage (`Where-Object`, `ForEach-Object`, `$_.Name -like ...`,
    /// or piped assignment): preserve upstream `pipe_cands` unchanged.
    Preserve,
    /// Non-path-producing command (`cat`, `Get-Content`, `grep`, etc.): clear `pipe_cands`.
    Clear,
    /// Path producer (`gci`, `Get-Item`, `echo`, `'path'`, `@('path')`, `$var`).
    Produced {
        cands: Vec<String>,
        is_dir_listing: bool,
    },
}

/// Extract target paths produced by an upstream pipeline stage (`Get-ChildItem`,
/// `gci`, `ls`, `dir`, `Get-Item`, `gi`, `Resolve-Path`, `echo`, `Write-Output`,
/// `find`, or PowerShell path literals/arrays `'.sigillum/spec-lock.manifest'` /
/// `@('...')`) while preserving upstream targets across `Where-Object` /
/// `ForEach-Object` / `$_` filter scriptblocks (`C1-RT-9`, `MR2-L-1`).
pub(super) fn pipe_producer_stage(seg: &Segment) -> PipeStage {
    let Some(ci) = command_index(seg) else {
        return if seg.piped_from_prev {
            PipeStage::Preserve
        } else {
            PipeStage::Clear
        };
    };
    let raw0 = seg.tokens[ci].text.trim();
    let low0 = raw0.to_ascii_lowercase();
    let stem = cmd_stem(raw0);
    if matches!(
        stem.as_str(),
        "where-object"
            | "where"
            | "?"
            | "select-object"
            | "select"
            | "sort-object"
            | "sort"
            | "foreach-object"
            | "foreach"
            | "%"
    ) {
        return PipeStage::Preserve;
    }
    // Inside a piped scriptblock (e.g. `Where-Object { $_.Name -like '*lock*' }`
    // or `ForEach-Object { $p = $_.FullName; ... }`), preserve upstream `pipe_cands`.
    if seg.piped_from_prev
        && (low0.starts_with("$_")
            || low0.starts_with("$psitem")
            || (seg.tokens[0].text.trim().starts_with('$')
                && seg
                    .tokens
                    .get(1)
                    .is_some_and(|n| matches!(n.text.trim(), "=" | "+="))))
    {
        return PipeStage::Preserve;
    }
    let is_dir_listing = matches!(
        stem.as_str(),
        "get-childitem" | "gci" | "ls" | "dir" | "find"
    );
    let is_producer = is_dir_listing
        || matches!(
            stem.as_str(),
            "get-item" | "gi" | "resolve-path" | "rvpa" | "echo" | "write-output"
        );
    if !is_producer {
        // PowerShell bare array/variable/path literal pipeline producer:
        // `'.sigillum/spec-lock.manifest' | Remove-Item`,
        // `@('.sigillum/spec-lock.manifest') | % { Remove-Item $_ }`,
        // `$p | Remove-Item` (`MR2-L-1`).
        if !seg.piped_from_prev {
            if raw0 == "@" {
                let cands: Vec<String> = seg.tokens[ci + 1..]
                    .iter()
                    .filter_map(token_path_value)
                    .collect();
                return PipeStage::Produced {
                    cands,
                    is_dir_listing: false,
                };
            }
            if raw0.starts_with('$')
                || (raw0.contains(['/', '\\', '.'])
                    && !matches!(
                        stem.as_str(),
                        "cat" | "type" | "get-content" | "gc" | "head" | "tail" | "git"
                    ))
            {
                let cands: Vec<String> = seg.tokens[ci..]
                    .iter()
                    .filter_map(token_path_value)
                    .collect();
                return PipeStage::Produced {
                    cands,
                    is_dir_listing: false,
                };
            }
        }
        return PipeStage::Clear;
    }
    let mut out = Vec::new();
    let args = &seg.tokens[ci + 1..];
    let mut i = 0;
    while i < args.len() {
        let raw = args[i].text.trim();
        let low = raw.to_ascii_lowercase();
        if matches!(low.as_str(), "-path" | "-literalpath") {
            if let Some(next) = args.get(i + 1) {
                if !next.text.trim().is_empty() {
                    out.push(expand_home_prefix(next.text.trim()));
                }
            }
            i += 2;
            continue;
        }
        if matches!(
            low.as_str(),
            "-filter" | "-include" | "-exclude" | "-depth" | "-attributes"
        ) {
            i += 2;
            continue;
        }
        if let Some(cand) = token_path_value(&args[i]) {
            out.push(cand);
        }
        i += 1;
    }
    if out.is_empty() && is_dir_listing {
        out.push(".".to_string());
    }
    PipeStage::Produced {
        cands: out,
        is_dir_listing,
    }
}

/// Extract the target path from a PowerShell variable assignment RHS that
/// constructs a file/directory object (`$f = Get-Item path`,
/// `$f = [IO.FileInfo]::new("path")`, `$f = [IO.FileInfo]"path"`,
/// `$f = New-Object IO.FileInfo "path"`, `$p = Join-Path a b`, `C2-RT-6`).
pub(super) fn extract_ps_ctor_path(rhs: &[String]) -> Option<String> {
    if rhs.len() < 2 {
        return None;
    }
    let head = rhs[0].trim().trim_matches(|c| c == '\'' || c == '"');
    let head_low = head.to_ascii_lowercase();
    let head_stem = cmd_stem(head);
    if head_stem == "join-path" {
        let parts: Vec<&str> = rhs[1..]
            .iter()
            .map(|s| s.trim().trim_matches(|c| c == '\'' || c == '"'))
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .collect();
        return (!parts.is_empty()).then(|| parts.join("/"));
    }
    let is_ctor = matches!(
        head_stem.as_str(),
        "get-item" | "gi" | "get-childitem" | "gci" | "resolve-path" | "rvpa" | "new-object"
    ) || head_low.contains("::new")
        || head_low.contains("::open")
        || (head.starts_with('[') && head.ends_with(']') && !head.contains("::"));
    if !is_ctor {
        return None;
    }
    let mut args: Vec<&str> = Vec::new();
    let mut i = 1usize;
    while i < rhs.len() {
        let raw = rhs[i].trim().trim_matches(|c| c == '\'' || c == '"');
        let low = raw.to_ascii_lowercase();
        if raw.is_empty() {
            i += 1;
            continue;
        }
        if low == "-typename" {
            i += 2;
            continue;
        }
        if raw.starts_with('-') {
            i += 1;
            continue;
        }
        if head_stem == "new-object"
            && args.is_empty()
            && (low.contains("fileinfo")
                || low.contains("directoryinfo")
                || low.contains("streamwriter")
                || low.contains("filestream"))
        {
            i += 1;
            continue;
        }
        args.push(raw);
        i += 1;
    }
    if args.is_empty() {
        return None;
    }
    if args.iter().any(|a| a.contains('+')) {
        let joined: String = args
            .iter()
            .filter(|&&a| a != "+")
            .flat_map(|a| a.split('+'))
            .map(|p| {
                p.trim()
                    .trim_matches(|c| matches!(c, '(' | ')' | '\'' | '"'))
                    .trim()
            })
            .collect();
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    Some(args[0].to_string())
}
