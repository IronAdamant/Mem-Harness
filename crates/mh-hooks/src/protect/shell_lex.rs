//! Quote-aware shell command lexer & compound-segment expander.

/// Strip PowerShell interior backtick escapes (``ga`te``) and cmd `^` escapes
/// (`ga^te`) so obfuscated commands cannot bypass shell guard token checks.
pub fn strip_shell_escapes(cmd: &str) -> String {
    cmd.chars().filter(|&c| c != '`' && c != '^').collect()
}

#[derive(Clone, Debug)]
pub(super) struct Tok {
    pub text: String,
    pub after_redir: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Segment {
    pub tokens: Vec<Tok>,
    pub has_file_redir: bool,
}

fn is_fd_dup(chars: &[char], idx: usize) -> Option<usize> {
    if chars.get(idx) != Some(&'>') || chars.get(idx + 1) != Some(&'&') {
        return None;
    }
    match chars.get(idx + 2) {
        Some(c) if c.is_ascii_digit() || *c == '-' => Some(idx + 3),
        _ => None,
    }
}

fn flush_tok(seg: &mut Segment, cur: &mut String, has_tok: &mut bool, after_redir: &mut bool) {
    if *has_tok {
        seg.tokens.push(Tok {
            text: std::mem::take(cur),
            after_redir: *after_redir,
        });
        *has_tok = false;
        *after_redir = false;
    }
}

/// Split a shell command into compound segments with quote-aware tokens,
/// preserving quoted args whole, stripping interior quote concatenation
/// (`ga''te` -> `gate`), distinguishing `2>&1` fd-dups from file redirections,
/// and splitting no-space `>`/`>>` and `.NET` `(`, `)`, `,` boundaries.
pub(super) fn parse_segments(cmd: &str) -> Vec<Segment> {
    let mut segs: Vec<Segment> = Vec::new();
    let mut seg = Segment::default();
    let mut cur = String::new();
    let mut has_tok = false;
    let mut after_redir = false;
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if (c == '\\' && chars.get(i + 1) == Some(&'"'))
                || (c == '`' && i + 1 < chars.len())
            {
                i += 1;
                cur.push(chars[i]);
            } else {
                cur.push(c);
            }
            i += 1;
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                has_tok = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                has_tok = true;
                i += 1;
            }
            '`' | '^' if i + 1 < chars.len() => {
                i += 1;
                cur.push(chars[i]);
                has_tok = true;
                i += 1;
            }
            ';' | '|' | '\n' | '\r' => {
                flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                if !seg.tokens.is_empty() || seg.has_file_redir {
                    segs.push(std::mem::take(&mut seg));
                }
                i += if c == '|' && chars.get(i + 1) == Some(&'|') {
                    2
                } else {
                    1
                };
            }
            '&' => {
                if chars.get(i + 1) == Some(&'>') {
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    seg.has_file_redir = true;
                    after_redir = true;
                    i += if chars.get(i + 2) == Some(&'>') { 3 } else { 2 };
                } else {
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    if !seg.tokens.is_empty() || seg.has_file_redir {
                        segs.push(std::mem::take(&mut seg));
                    }
                    i += if chars.get(i + 1) == Some(&'&') { 2 } else { 1 };
                }
            }
            '>' => {
                let fd_only = has_tok && matches!(cur.as_str(), "0" | "1" | "2" | "*");
                if let Some(next_i) = is_fd_dup(&chars, i) {
                    if fd_only {
                        cur.clear();
                        has_tok = false;
                    } else {
                        flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    }
                    i = next_i;
                } else {
                    if fd_only {
                        cur.clear();
                        has_tok = false;
                    } else {
                        flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    }
                    seg.has_file_redir = true;
                    after_redir = true;
                    i += if chars.get(i + 1) == Some(&'>') { 2 } else { 1 };
                }
            }
            '(' | ')' | ',' => {
                flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                i += 1;
            }
            w if w.is_whitespace() => {
                flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                i += 1;
            }
            _ => {
                cur.push(c);
                has_tok = true;
                i += 1;
            }
        }
    }
    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
    if !seg.tokens.is_empty() || seg.has_file_redir {
        segs.push(seg);
    }
    segs
}

pub(super) fn cmd_stem(raw: &str) -> String {
    let low = raw.to_ascii_lowercase().replace('\\', "/");
    let base = low.rsplit('/').next().unwrap_or(&low);
    base.strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".bat"))
        .unwrap_or(base)
        .to_string()
}

/// Index of the actual command token in `seg`, skipping shell prefixes (`env`,
/// `VAR=val`, `.`, `call`, `start`).
pub(super) fn command_index(seg: &Segment) -> Option<usize> {
    let mut i = 0;
    while i < seg.tokens.len() {
        let t = seg.tokens[i].text.as_str();
        if t.is_empty() || matches!(t, "." | "call" | "env" | "start" | "command") {
            i += 1;
            continue;
        }
        if t.contains('=') && !t.starts_with('-') && !t.contains('/') && !t.contains('\\') {
            i += 1;
            continue;
        }
        return Some(i);
    }
    None
}

/// Expand shell wrappers (`cmd /c ...`, `powershell -c ...`, `bash -c ...`) into
/// flat segments so nested invocations are inspected identically.
pub(super) fn expand_segments(cmd: &str, depth: usize) -> Vec<Segment> {
    let raw = parse_segments(cmd);
    if depth >= 3 {
        return raw;
    }
    let mut out = Vec::new();
    for seg in raw {
        let mut inner_cmd: Option<String> = None;
        if let Some(ci) = command_index(&seg) {
            let stem = cmd_stem(&seg.tokens[ci].text);
            let rest = &seg.tokens[ci + 1..];
            if stem == "cmd" {
                if let Some((pos, inline)) = rest.iter().enumerate().find_map(|(idx, t)| {
                    let low = t.text.to_ascii_lowercase();
                    if low == "/c" || low == "/k" {
                        Some((idx, None))
                    } else if low.starts_with("/c") || low.starts_with("/k") {
                        Some((idx, Some(&t.text[2..])))
                    } else {
                        None
                    }
                }) {
                    let mut parts: Vec<&str> = Vec::new();
                    if let Some(s) = inline.filter(|s| !s.trim().is_empty()) {
                        parts.push(s);
                    }
                    parts.extend(rest[pos + 1..].iter().map(|t| t.text.as_str()));
                    if !parts.is_empty() {
                        inner_cmd = Some(parts.join(" "));
                    }
                }
            } else if matches!(stem.as_str(), "powershell" | "pwsh" | "sh" | "bash") {
                if let Some(pos) = rest.iter().position(|t| {
                    matches!(
                        t.text.to_ascii_lowercase().as_str(),
                        "-c" | "-command" | "/c"
                    )
                }) {
                    let joined: Vec<&str> =
                        rest[pos + 1..].iter().map(|t| t.text.as_str()).collect();
                    if !joined.is_empty() {
                        inner_cmd = Some(joined.join(" "));
                    }
                }
            }
        }
        out.push(seg);
        if let Some(ic) = inner_cmd {
            out.extend(expand_segments(&ic, depth + 1));
        }
    }
    out
}
