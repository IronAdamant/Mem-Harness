//! Compound shell-wrapper expansion (`cmd /c`, `powershell`, `sh -c`, `iex`,
//! `Start-Process`, `forfiles`, `find -exec`, `xargs`) with fail-closed depth cap (MH2-2).

use super::shell_lex::{
    cmd_stem, expand_home_prefix, parse_segments, strip_posix_backslash_escapes, Segment, Tok,
};
use super::shell_ps::{
    extract_iex_command, extract_ps_encoded, extract_shell_inline_command,
    extract_start_process_command, PsEncoded,
};
use std::path::{Path, PathBuf};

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

/// Compute the effective working directory for `seg` after honoring any
/// leading `env -C <dir>` / `env --chdir=<dir>` (or `sudo -D <dir>`) prefix
/// tokens skipped by [`command_index`], expanding shell variables via `vars`.
pub(super) fn env_prefix_effective_cwd(
    base: &Path,
    seg: &Segment,
    ci: usize,
    vars: &super::shell_vars::VarTable,
) -> PathBuf {
    let mut dir = base.to_path_buf();
    let prefix = &seg.tokens[..ci.min(seg.tokens.len())];
    let mut i = 0;
    while i < prefix.len() {
        let stem = cmd_stem(&prefix[i].text);
        if stem == "env" {
            i += 1;
            while i < prefix.len() {
                let raw = prefix[i].text.trim();
                if raw == "--" {
                    i += 1;
                    break;
                }
                if matches!(raw, "-C" | "--chdir") {
                    if let Some(next) = prefix.get(i + 1) {
                        let exp = vars.expand(next.text.trim());
                        let v = if next.unquoted_backslash {
                            strip_posix_backslash_escapes(&exp).unwrap_or(exp)
                        } else {
                            exp
                        };
                        let p = PathBuf::from(expand_home_prefix(&v));
                        dir = if p.is_absolute() { p } else { dir.join(p) };
                    }
                    i += 2;
                    continue;
                }
                if let Some(val) = raw
                    .strip_prefix("--chdir=")
                    .or_else(|| raw.strip_prefix("-C").filter(|s| !s.is_empty()))
                {
                    let exp = vars.expand(val.trim());
                    let v = if prefix[i].unquoted_backslash {
                        strip_posix_backslash_escapes(&exp).unwrap_or(exp)
                    } else {
                        exp
                    };
                    let p = PathBuf::from(expand_home_prefix(&v));
                    dir = if p.is_absolute() { p } else { dir.join(p) };
                    i += 1;
                    continue;
                }
                if matches!(raw, "-u" | "--unset") {
                    i += 2;
                    continue;
                }
                if raw.starts_with('-') || is_env_assignment(raw) {
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        if stem == "sudo" {
            i += 1;
            while i < prefix.len() {
                let raw = prefix[i].text.trim();
                if raw == "--" {
                    i += 1;
                    break;
                }
                if matches!(raw, "-D" | "--chdir") {
                    if let Some(next) = prefix.get(i + 1) {
                        let exp = vars.expand(next.text.trim());
                        let v = if next.unquoted_backslash {
                            strip_posix_backslash_escapes(&exp).unwrap_or(exp)
                        } else {
                            exp
                        };
                        let p = PathBuf::from(expand_home_prefix(&v));
                        dir = if p.is_absolute() { p } else { dir.join(p) };
                    }
                    i += 2;
                    continue;
                }
                if let Some(val) = raw
                    .strip_prefix("--chdir=")
                    .or_else(|| raw.strip_prefix("-D").filter(|s| !s.is_empty()))
                {
                    let exp = vars.expand(val.trim());
                    let v = if prefix[i].unquoted_backslash {
                        strip_posix_backslash_escapes(&exp).unwrap_or(exp)
                    } else {
                        exp
                    };
                    let p = PathBuf::from(expand_home_prefix(&v));
                    dir = if p.is_absolute() { p } else { dir.join(p) };
                    i += 1;
                    continue;
                }
                if matches!(
                    raw,
                    "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-T" | "-U"
                ) {
                    i += 2;
                    continue;
                }
                if raw.starts_with('-') {
                    i += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        i += 1;
    }
    dir
}

/// Index of the actual command token in `seg`, case-insensitively skipping
/// wrapper prefixes & flags (`call`, `start /b`, `env -i/-u`, `sudo`, `timeout`,
/// `nohup`, `nice`, `exec`, `command`, `VAR=a/b`, PS `$var =` / `[void]`).
pub(super) fn command_index(seg: &Segment) -> Option<usize> {
    let mut i = 0;
    while i < seg.tokens.len() {
        if seg.tokens[i].after_redir || seg.tokens[i].after_stdin_redir {
            i += 1;
            continue;
        }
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
            "." | "source" => {
                i += 1;
                if seg.tokens.get(i).is_some_and(|tok| tok.text.trim() == "--") {
                    i += 1;
                }
            }
            "call" | "nohup" | "time" | "setsid" | "then" | "do" | "else" | "!" => {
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
                // `env -S` / `--split-string` splits a command string and executes it;
                // leave it at `i` so `extract_wrapper_inner` expands the inner command.
                let mut j = i + 1;
                let mut has_split = false;
                while let Some(arg) = seg.tokens.get(j).map(|x| x.text.trim()) {
                    if arg == "--" {
                        j += 1;
                        break;
                    }
                    if matches!(arg, "-S" | "--split-string")
                        || arg.starts_with("-S")
                        || arg.starts_with("--split-string=")
                    {
                        has_split = true;
                        break;
                    }
                    if matches!(arg, "-u" | "--unset" | "-C" | "--chdir") {
                        j += 2;
                    } else if arg.starts_with('-') || is_env_assignment(arg) {
                        j += 1;
                    } else {
                        break;
                    }
                }
                if has_split {
                    return Some(i);
                }
                i = j;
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
            "arch" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if arg == "-e" {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "caffeinate" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(arg, "-t" | "-w") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "xcrun" => {
                i += 1;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(arg, "--sdk" | "--toolchain") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            "script" => {
                i += 1;
                let mut skipped_file = false;
                while let Some(arg) = seg.tokens.get(i).map(|x| x.text.trim()) {
                    if arg == "--" {
                        i += 1;
                        break;
                    }
                    if matches!(arg, "-t" | "-c") {
                        i += 2;
                    } else if arg.starts_with('-') {
                        i += 1;
                    } else if !skipped_file && seg.tokens.get(i + 1).is_some() {
                        // macOS `script [-q] <transcript_file> <command> [args...]`
                        skipped_file = true;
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
        "sh" | "bash" | "zsh" | "dash" | "ksh" => extract_shell_inline_command(&stem, rest)
            .or_else(|| {
                prev.filter(|_| seg.piped_from_prev)
                    .and_then(extract_piped_text_payload)
            }),
        "eval" => {
            let joined: Vec<&str> = rest
                .iter()
                .map(|t| t.text.trim())
                .filter(|t| !t.is_empty() && *t != "--")
                .collect();
            (!joined.is_empty()).then(|| joined.join(" "))
        }
        "env" => extract_env_split_string(rest),
        "zip" => extract_zip_test_command(rest),
        "bilanx" => extract_bilanx_cli_cmds(rest),
        "praxis" | "chisel" => extract_subcmd_run_cmd(rest),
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
        other if super::shell_script::is_script_interpreter(other) => {
            if super::shell_script::script_inline_code_for(other, rest).is_some() {
                None
            } else {
                prev.filter(|_| seg.piped_from_prev)
                    .and_then(extract_piped_text_payload)
                    .map(|body| {
                        let flag = if matches!(
                            other,
                            "node" | "deno" | "bun" | "ruby" | "perl" | "osascript" | "lua"
                        ) || other.starts_with("lua")
                        {
                            "-e"
                        } else if other == "php" {
                            "-r"
                        } else {
                            "-c"
                        };
                        format!("{other} {flag} {}", shell_quote_tok(&body))
                    })
            }
        }
        _ => None,
    }
}

fn extract_zip_test_command(rest: &[Tok]) -> Option<String> {
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].text.trim();
        if arg == "--" {
            break;
        }
        if matches!(arg, "-TT" | "--unzip-command") {
            return rest
                .get(i + 1)
                .map(|t| t.text.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        if let Some(val) = arg
            .strip_prefix("--unzip-command=")
            .or_else(|| arg.strip_prefix("-TT"))
            .filter(|s| !s.is_empty())
        {
            return Some(val.trim().to_string());
        }
        i += 1;
    }
    None
}

fn extract_env_split_string(rest: &[Tok]) -> Option<String> {
    let mut chdir: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].text.trim();
        if arg == "--" {
            return None;
        }
        if matches!(arg, "-C" | "--chdir") {
            if let Some(next) = rest.get(i + 1) {
                let v = next.text.trim();
                if !v.is_empty() {
                    chdir = Some(v.to_string());
                }
            }
            i += 2;
            continue;
        }
        if let Some(val) = arg
            .strip_prefix("--chdir=")
            .or_else(|| arg.strip_prefix("-C"))
            .filter(|s| !s.is_empty())
        {
            chdir = Some(val.trim().to_string());
            i += 1;
            continue;
        }
        if matches!(arg, "-S" | "--split-string") {
            let payload = rest.get(i + 1).map(|t| t.text.trim()).unwrap_or("");
            let tail: Vec<&str> = rest[i + 2..]
                .iter()
                .map(|t| t.text.trim())
                .filter(|t| !t.is_empty())
                .collect();
            let mut parts = Vec::new();
            if !payload.is_empty() {
                parts.push(payload);
            }
            parts.extend(tail);
            if parts.is_empty() {
                return None;
            }
            let joined = parts.join(" ");
            return Some(match chdir {
                Some(dir) => format!("(cd {} && {joined})", shell_quote_tok(&dir)),
                None => joined,
            });
        }
        if let Some(val) = arg
            .strip_prefix("--split-string=")
            .or_else(|| arg.strip_prefix("-S"))
            .filter(|s| !s.is_empty())
        {
            let mut parts = vec![val];
            parts.extend(
                rest[i + 1..]
                    .iter()
                    .map(|t| t.text.trim())
                    .filter(|t| !t.is_empty()),
            );
            let joined = parts.join(" ");
            return Some(match chdir {
                Some(dir) => format!("(cd {} && {joined})", shell_quote_tok(&dir)),
                None => joined,
            });
        }
        if matches!(arg, "-u" | "--unset") {
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

fn extract_subcmd_run_cmd(rest: &[Tok]) -> Option<String> {
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].text.trim();
        let low = t.to_ascii_lowercase();
        if low == "run" {
            i += 1;
            break;
        }
        if matches!(
            low.as_str(),
            "--root" | "--project-root" | "--store-dir" | "--db" | "--config"
        ) {
            i += 2;
        } else if t.starts_with('-') {
            i += 1;
        } else {
            return None;
        }
    }
    if i >= rest.len() {
        return None;
    }
    let tail = &rest[i..];
    if let Some(dd) = tail.iter().position(|t| t.text.trim() == "--") {
        let parts: Vec<String> = tail[dd + 1..]
            .iter()
            .map(|t| t.text.trim())
            .filter(|s| !s.is_empty())
            .map(shell_quote_tok)
            .collect();
        return (!parts.is_empty()).then(|| parts.join(" "));
    }
    let mut j = 0;
    while j < tail.len() {
        let t = tail[j].text.trim();
        let low = t.to_ascii_lowercase();
        if matches!(low.as_str(), "--cmd" | "--command") {
            return tail
                .get(j + 1)
                .map(|n| n.text.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        if let Some(val) = low
            .starts_with("--cmd=")
            .then(|| &t["--cmd=".len()..])
            .or_else(|| {
                low.starts_with("--command=")
                    .then(|| &t["--command=".len()..])
            })
        {
            let v = val.trim();
            return (!v.is_empty()).then(|| v.to_string());
        }
        if matches!(
            low.as_str(),
            "--root"
                | "--project-root"
                | "--store-dir"
                | "--timeout-ms"
                | "--timeout"
                | "--cwd"
                | "--label"
                | "--id"
                | "--suite"
        ) {
            j += 2;
            continue;
        }
        if t.starts_with('-') {
            j += 1;
            continue;
        }
        let parts: Vec<String> = tail[j..]
            .iter()
            .map(|x| x.text.trim())
            .filter(|s| !s.is_empty())
            .map(shell_quote_tok)
            .collect();
        return (!parts.is_empty()).then(|| parts.join(" "));
    }
    None
}

fn extract_bilanx_cli_cmds(rest: &[Tok]) -> Option<String> {
    let mut cmds = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].text.trim();
        let low = t.to_ascii_lowercase();
        if matches!(low.as_str(), "--ref-cmd" | "--target-cmd") {
            if let Some(next) = rest.get(i + 1) {
                let v = next.text.trim();
                if !v.is_empty() {
                    cmds.push(v.to_string());
                }
            }
            i += 2;
            continue;
        }
        if let Some(val) = low
            .starts_with("--ref-cmd=")
            .then(|| &t["--ref-cmd=".len()..])
            .or_else(|| {
                low.starts_with("--target-cmd=")
                    .then(|| &t["--target-cmd=".len()..])
            })
        {
            let v = val.trim();
            if !v.is_empty() {
                cmds.push(v.to_string());
            }
        }
        i += 1;
    }
    (!cmds.is_empty()).then(|| cmds.join(" ; "))
}

fn extract_piped_text_payload(prev: &Segment) -> Option<String> {
    let ci = command_index(prev)?;
    let stem = cmd_stem(&prev.tokens[ci].text);
    if !matches!(
        stem.as_str(),
        "echo" | "printf" | "write-output" | "write" | "print"
    ) {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    let mut skipped_printf_fmt = false;
    for tok in &prev.tokens[ci + 1..] {
        let t = tok.text.trim();
        if t.is_empty() {
            continue;
        }
        if stem == "echo" && parts.is_empty() && matches!(t, "-n" | "-e" | "-E" | "-ne" | "-en") {
            continue;
        }
        if stem == "printf" && !skipped_printf_fmt {
            skipped_printf_fmt = true;
            if t.contains('%') && prev.tokens.len() > ci + 2 {
                // Skip format specifier (`printf '%s\n' 'cmd'`) so the payload is parsed as the command.
                continue;
            }
        }
        parts.push(t);
    }
    let joined = parts.join(" ");
    let trimmed = joined.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Extract inner executable bodies from POSIX `$(...)`, `<(...)`, `>(...)`, and
/// paired backtick `` `...` `` command substitutions (quote-aware).
fn extract_posix_substitutions(cmd: &str) -> Vec<String> {
    let chars: Vec<char> = cmd.chars().collect();
    let len = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < len {
        let c = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if c == '\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if c == '\'' && !in_double {
            in_single = true;
            i += 1;
            continue;
        }
        if c == '"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        let is_dollar_sub = c == '$' && chars.get(i + 1) == Some(&'(');
        let is_zsh_eq_sub = !in_double
            && c == '='
            && chars.get(i + 1) == Some(&'(')
            && (i == 0
                || chars[i - 1].is_whitespace()
                || matches!(chars[i - 1], ';' | '&' | '|' | '(' | '{'));
        let is_proc_sub = (!in_double && matches!(c, '<' | '>') && chars.get(i + 1) == Some(&'('))
            || is_zsh_eq_sub;
        if is_dollar_sub || is_proc_sub {
            let start = i + 2;
            let mut j = start;
            let mut depth = 1usize;
            let mut sub_single = false;
            let mut sub_double = false;
            while j < len && depth > 0 {
                let ch = chars[j];
                if sub_single {
                    if ch == '\'' {
                        sub_single = false;
                    }
                } else if ch == '\\' && j + 1 < len {
                    j += 1;
                } else if ch == '\'' && !sub_double {
                    sub_single = true;
                } else if ch == '"' {
                    sub_double = !sub_double;
                } else if !sub_double && ch == '(' {
                    depth += 1;
                } else if !sub_double && ch == ')' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                j += 1;
            }
            if depth == 0 && j > start {
                let inner: String = chars[start..j].iter().collect();
                let trimmed = inner.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
                // `case x in pat) cmd ;; esac` or heredoc `)` inside `$(...)` can close
                // `depth` prematurely; also extract up to the last `)` in the command
                // when another `)` follows so trailing statements are never skipped.
                let tail_has_close = chars[j + 1..].contains(&')');
                if tail_has_close
                    && (trimmed.contains("case ")
                        || trimmed.contains("<<")
                        || trimmed.contains('\n'))
                {
                    if let Some(last_close) = chars.iter().rposition(|&ch| ch == ')') {
                        if last_close > j {
                            let full_inner: String = chars[start..last_close].iter().collect();
                            let ft = full_inner.trim();
                            if !ft.is_empty() {
                                out.push(ft.to_string());
                            }
                        }
                    }
                }
                i = j + 1;
                continue;
            }
        }
        if c == '`' {
            let start = i + 1;
            let mut j = start;
            while j < len {
                if chars[j] == '\\' && j + 1 < len {
                    j += 2;
                    continue;
                }
                if chars[j] == '`' {
                    break;
                }
                j += 1;
            }
            if j < len && chars[j] == '`' && j > start {
                let inner: String = chars[start..j].iter().collect();
                let trimmed = inner.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Extract heredoc (`<< 'EOF' ... EOF`) and herestring (`<<< '...'`) payloads
/// fed into shells (`sh`/`bash`/`zsh`/`dash`/`ksh`) or script interpreters
/// (`python*`/`node`/`ruby`/`perl`/`php`/`osascript`/`swift`).
fn extract_heredoc_expansions(cmd: &str) -> Vec<String> {
    let lines: Vec<&str> = cmd.lines().collect();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < lines.len() {
        let line = lines[idx];
        // Herestring `<<< <payload>` on a single line (supports both `cmd <<< "..."` and `<<< "..." cmd`).
        if let Some((head, tail)) = line.split_once("<<<") {
            let (payload, after_cmd) = split_herestring_payload_and_tail(tail.trim());
            if !payload.is_empty() {
                if let Some(expanded) = wrap_heredoc_target(head, &payload)
                    .or_else(|| wrap_heredoc_target(after_cmd, &payload))
                {
                    out.push(expanded);
                }
            }
        } else if let Some((head, after)) = line.split_once("<<") {
            let rest = after.trim_start_matches('-').trim_start();
            let raw_after = rest.trim_start_matches(['\'', '"', '\\']);
            let delim_len = raw_after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                .count();
            let delim = &raw_after[..delim_len];
            let post_delim = raw_after[delim_len..]
                .trim_start_matches(['\'', '"'])
                .trim();
            if !delim.is_empty() && idx + 1 < lines.len() {
                let mut body_lines = Vec::new();
                let mut end = idx + 1;
                while end < lines.len() {
                    if lines[end].trim() == delim {
                        break;
                    }
                    body_lines.push(lines[end]);
                    end += 1;
                }
                let body = body_lines.join("\n");
                if !body.trim().is_empty() {
                    if let Some(expanded) = wrap_heredoc_target(post_delim, &body)
                        .or_else(|| wrap_heredoc_target(head, &body))
                    {
                        out.push(expanded);
                    }
                }
                idx = end + 1;
                continue;
            }
        }
        idx += 1;
    }
    out
}

fn split_herestring_payload_and_tail(tail: &str) -> (String, &str) {
    let bytes = tail.as_bytes();
    if let Some(&q) = bytes.first().filter(|&&b| b == b'\'' || b == b'"') {
        let mut i = 1usize;
        let mut escaped = false;
        while i < bytes.len() {
            if q == b'"' && escaped {
                escaped = false;
            } else if q == b'"' && bytes[i] == b'\\' {
                escaped = true;
            } else if bytes[i] == q {
                let payload = tail[1..i].trim().to_string();
                let rest = tail[i + 1..].trim();
                return (payload, rest);
            }
            i += 1;
        }
    }
    match tail.find(char::is_whitespace) {
        Some(pos) => (tail[..pos].trim().to_string(), tail[pos..].trim()),
        None => (tail.trim().to_string(), ""),
    }
}

fn wrap_heredoc_target(head: &str, body: &str) -> Option<String> {
    let head_segs = parse_segments(head);
    for seg in head_segs.iter().rev() {
        let Some(ci) = command_index(seg) else {
            continue;
        };
        let stem = cmd_stem(&seg.tokens[ci].text);
        if matches!(stem.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh") {
            return Some(body.to_string());
        }
        if super::shell_script::is_script_interpreter(&stem) {
            let flag = if matches!(
                stem.as_str(),
                "node" | "deno" | "bun" | "ruby" | "perl" | "osascript" | "lua"
            ) || stem.starts_with("lua")
            {
                "-e"
            } else if stem == "php" {
                "-r"
            } else {
                "-c"
            };
            return Some(format!("{stem} {flag} {}", shell_quote_tok(body)));
        }
    }
    None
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
    for sub in extract_posix_substitutions(cmd)
        .into_iter()
        .chain(extract_heredoc_expansions(cmd))
    {
        if depth >= MAX_EXPAND_DEPTH {
            depth_exceeded = true;
        } else {
            let (mut nested, nested_over) = expand_segments(&sub, depth + 1);
            // Isolate command/process substitutions so a `cd` inside one cannot
            // leak into subsequent substitutions or outer segments.
            for seg in &mut nested {
                seg.subshell_depth += 1;
            }
            if let Some(first) = nested.first_mut() {
                first.min_depth_before = 0;
            }
            out.extend(nested);
            depth_exceeded |= nested_over;
        }
    }
    (out, depth_exceeded)
}
