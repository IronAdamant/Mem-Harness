//! Compound shell-wrapper expansion (`cmd /c`, `powershell`, `sh -c`, `iex`,
//! `Start-Process`, `forfiles`, `find -exec`, `xargs`) with fail-closed depth cap (MH2-2).

use super::shell_lex::{cmd_stem, parse_segments, Segment, Tok};
use super::shell_ps::{
    extract_iex_command, extract_ps_encoded, extract_shell_inline_command,
    extract_start_process_command, PsEncoded,
};

/// Maximum nested shell wrapper expansion depth; deeper nesting fails closed.
pub(super) const MAX_EXPAND_DEPTH: usize = 3;

fn is_env_assignment(tok: &str) -> bool {
    let Some((lhs, _)) = tok.split_once('=') else {
        return false;
    };
    let mut bytes = lhs.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_ps_type_cast(tok: &str) -> bool {
    tok.starts_with('[') && tok.ends_with(']') && tok.len() >= 3 && !tok.contains("::")
}

/// Index of the actual command token in `seg`, case-insensitively skipping
/// wrapper prefixes & flags (`call`, `start /b`, `env -i/-u`, `sudo`, `timeout`,
/// `nohup`, `nice`, `exec`, `command`, `VAR=a/b`, PS `$var =` / `[void]`).
pub(super) fn command_index(seg: &Segment) -> Option<usize> {
    let mut i = 0;
    while i < seg.tokens.len() {
        let t = seg.tokens[i].text.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }
        if t.starts_with('$')
            && seg
                .tokens
                .get(i + 1)
                .is_some_and(|n| matches!(n.text.trim(), "=" | "+="))
        {
            i += 2;
            continue;
        }
        if is_ps_type_cast(t) || is_env_assignment(t) {
            i += 1;
            continue;
        }
        let stem = cmd_stem(t);
        match stem.as_str() {
            "." | "source" | "call" | "nohup" | "time" | "setsid" | "then" | "do" | "else"
            | "!" => {
                i += 1;
            }
            "command" | "builtin" | "exec" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if arg == "-a" {
                        i += 2;
                    } else if arg.starts_with('-') && arg.len() > 1 {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "start" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    let low = arg.to_ascii_lowercase();
                    if matches!(low.as_str(), "/d" | "/node" | "/affinity") {
                        i += 2;
                    } else if low.starts_with('/') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "env" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(
                        arg,
                        "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"
                    ) {
                        i += 2;
                    } else if arg.starts_with('-') || is_env_assignment(arg) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "sudo" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(
                        arg,
                        "-u" | "-g" | "-C" | "-D" | "-h" | "-p" | "-r" | "-t" | "-T" | "-U"
                    ) {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "timeout" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(arg, "-k" | "-s" | "--kill-after" | "--signal") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        i += 1;
                        break;
                    }
                }
            }
            "nice" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(arg, "-n" | "--adjustment") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "stdbuf" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if matches!(arg, "-i" | "-o" | "-e") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            _ => return Some(i),
        }
    }
    None
}

fn shell_quote_tok(s: &str) -> String {
    if s.chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | ';' | '&' | '|' | '{' | '}'))
    {
        format!("\"{}\"", s.replace('"', "\\\""))
    } else {
        s.to_string()
    }
}

/// Extract upstream non-flag arguments from a piped producer segment
/// (e.g. `echo specs/auth.spec.md` -> `["specs/auth.spec.md"]`,
/// `find specs -name '*.md'` -> `["specs"]`) for downstream `xargs`.
fn upstream_pipe_candidates(prev: &Segment) -> Vec<String> {
    let Some(ci) = command_index(prev) else {
        return Vec::new();
    };
    let stem = cmd_stem(&prev.tokens[ci].text);
    let args = &prev.tokens[ci + 1..];
    if stem == "find" {
        return find_search_roots(args);
    }
    let mut out = Vec::new();
    for tok in args {
        let t = tok.text.trim();
        if t.is_empty() || t.starts_with('-') {
            continue;
        }
        out.push(t.to_string());
    }
    out
}

pub(super) fn find_search_roots(args: &[Tok]) -> Vec<String> {
    let mut roots = Vec::new();
    for tok in args {
        let t = tok.text.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with('-') || matches!(t, "!" | "(" | ")") {
            break;
        }
        roots.push(t.to_string());
    }
    if roots.is_empty() {
        roots.push(".".to_string());
    }
    roots
}

fn extract_find_exec_command(rest: &[Tok]) -> Option<String> {
    let roots = find_search_roots(rest);
    let exec_pos = rest.iter().position(|t| {
        let low = t.text.to_ascii_lowercase();
        matches!(low.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
    })?;
    let mut cmd_toks: Vec<String> = Vec::new();
    for tok in &rest[exec_pos + 1..] {
        let t = tok.text.trim();
        if t == "+" || t == ";" || t == "\\;" {
            break;
        }
        if t == "{}" {
            for r in &roots {
                cmd_toks.push(shell_quote_tok(r));
            }
        } else if t.contains("{}") {
            for r in &roots {
                cmd_toks.push(shell_quote_tok(&t.replace("{}", r)));
            }
        } else if !t.is_empty() {
            cmd_toks.push(shell_quote_tok(t));
        }
    }
    (!cmd_toks.is_empty()).then(|| cmd_toks.join(" "))
}

fn extract_xargs_command(rest: &[Tok], upstream: &[String]) -> Option<String> {
    let mut i = 0;
    let mut repl_str: Option<String> = None;
    while i < rest.len() {
        let t = rest[i].text.trim();
        if t == "--" {
            i += 1;
            break;
        }
        if matches!(t, "-I" | "-J" | "--replace") {
            if let Some(v) = rest.get(i + 1) {
                repl_str = Some(v.text.clone());
            }
            i += 2;
            continue;
        }
        if let Some(v) = t.strip_prefix("-I").filter(|s| !s.is_empty()) {
            repl_str = Some(v.to_string());
            i += 1;
            continue;
        }
        if matches!(
            t,
            "-n" | "-L" | "-P" | "-d" | "-E" | "-e" | "-s" | "-a" | "--max-args" | "--max-procs"
        ) {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    if i >= rest.len() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut substituted = false;
    for tok in &rest[i..] {
        let t = tok.text.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(ref marker) = repl_str {
            if !marker.is_empty() && t.contains(marker.as_str()) {
                substituted = true;
                if upstream.is_empty() {
                    parts.push(shell_quote_tok(t));
                } else {
                    for u in upstream {
                        parts.push(shell_quote_tok(&t.replace(marker.as_str(), u)));
                    }
                }
                continue;
            }
        }
        parts.push(shell_quote_tok(t));
    }
    if !substituted {
        for u in upstream {
            parts.push(shell_quote_tok(u));
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn extract_forfiles_command(rest: &[Tok]) -> Option<String> {
    let mut dir = ".".to_string();
    let mut inner: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let low = rest[i].text.trim().to_ascii_lowercase();
        if low == "/p" || low == "-p" {
            if let Some(next) = rest.get(i + 1) {
                let v = next.text.trim();
                if !v.is_empty() {
                    dir = v.to_string();
                }
            }
            i += 2;
            continue;
        }
        if low == "/c" || low == "-c" {
            if let Some(next) = rest.get(i + 1) {
                let v = next.text.trim();
                if !v.is_empty() {
                    inner = Some(v.to_string());
                }
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    let cmd = inner?;
    let mut replaced = cmd;
    for placeholder in [
        "@file", "@FILE", "@path", "@PATH", "@relpath", "@RELPATH", "@fname", "@FNAME",
    ] {
        if replaced.contains(placeholder) {
            replaced = replaced.replace(placeholder, &dir);
        }
    }
    Some(replaced)
}

fn is_scriptblock_create_tok(raw: &str) -> bool {
    raw.trim()
        .to_ascii_lowercase()
        .ends_with("scriptblock]::create")
}

/// Extract inner command from PowerShell `Invoke-Command` / `icm` or
/// `[scriptblock]::Create('...')` (`MR2-L-1`).
fn extract_invoke_or_scriptblock(rest: &[Tok]) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].text.trim();
        let low = t.to_ascii_lowercase();
        if t.is_empty()
            || is_scriptblock_create_tok(t)
            || matches!(
                low.as_str(),
                ".invoke" | ".invokeasdelegate" | "-scriptblock" | "-command" | "-sb"
            )
        {
            i += 1;
            continue;
        }
        if matches!(
            low.as_str(),
            "-computername"
                | "-cn"
                | "-session"
                | "-credential"
                | "-port"
                | "-configurationname"
                | "-jobname"
        ) {
            i += 2;
            continue;
        }
        if low.starts_with('-') {
            if let Some((_, val)) = t.split_once(':') {
                if (low.starts_with("-scriptblock:") || low.starts_with("-command:"))
                    && !val.trim().is_empty()
                {
                    parts.push(val.trim());
                }
            }
            i += 1;
            continue;
        }
        parts.push(t);
        i += 1;
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn extract_wrapper_inner(seg: &Segment, prev: Option<&Segment>) -> Option<String> {
    let ci = command_index(seg)?;
    let raw_cmd = seg.tokens[ci].text.as_str();
    let stem = cmd_stem(raw_cmd);
    let rest = &seg.tokens[ci + 1..];
    if is_scriptblock_create_tok(raw_cmd) {
        return extract_invoke_or_scriptblock(rest);
    }
    match stem.as_str() {
        "cmd" => {
            let (pos, inline) = rest.iter().enumerate().find_map(|(idx, t)| {
                let low = t.text.to_ascii_lowercase();
                if low == "/c" || low == "/k" {
                    Some((idx, None))
                } else if low.starts_with("/c") || low.starts_with("/k") {
                    Some((idx, Some(&t.text[2..])))
                } else {
                    None
                }
            })?;
            let mut parts: Vec<&str> = Vec::new();
            if let Some(s) = inline.filter(|s| !s.trim().is_empty()) {
                parts.push(s);
            }
            parts.extend(rest[pos + 1..].iter().map(|t| t.text.as_str()));
            (!parts.is_empty()).then(|| parts.join(" "))
        }
        "powershell" | "pwsh" => match extract_ps_encoded(rest) {
            PsEncoded::Decoded { text, .. } => Some(text),
            PsEncoded::None => extract_shell_inline_command(&stem, rest),
            PsEncoded::Undecodable => None,
        },
        "sh" | "bash" | "zsh" | "dash" | "ksh" => extract_shell_inline_command(&stem, rest),
        "iex" | "invoke-expression" => extract_iex_command(rest),
        "invoke-command" | "icm" => extract_invoke_or_scriptblock(rest),
        "start-process" | "saps" => extract_start_process_command(rest),
        "for" => super::shell_deobf::expand_cmd_for_loop(rest),
        "forfiles" => extract_forfiles_command(rest),
        "find" => extract_find_exec_command(rest),
        "xargs" => {
            let upstream = prev
                .filter(|_| seg.piped_from_prev)
                .map(upstream_pipe_candidates)
                .unwrap_or_default();
            extract_xargs_command(rest, &upstream)
        }
        _ => None,
    }
}

/// Expand shell wrappers into flat segments up to [`MAX_EXPAND_DEPTH`].
/// Returns `(segments, depth_exceeded)` where `depth_exceeded == true` signals
/// a wrapper still required expansion past `MAX_EXPAND_DEPTH` (caller must fail closed).
pub(super) fn expand_segments(cmd: &str, depth: usize) -> (Vec<Segment>, bool) {
    let raw = parse_segments(cmd);
    let mut out = Vec::new();
    let mut depth_exceeded = false;
    for idx in 0..raw.len() {
        let prev = idx.checked_sub(1).and_then(|p| raw.get(p));
        let inner_cmd = extract_wrapper_inner(&raw[idx], prev);
        out.push(raw[idx].clone());
        if let Some(ic) = inner_cmd {
            if depth >= MAX_EXPAND_DEPTH {
                depth_exceeded = true;
            } else {
                let (nested, nested_over) = expand_segments(&ic, depth + 1);
                out.extend(nested);
                depth_exceeded |= nested_over;
            }
        }
    }
    (out, depth_exceeded)
}
