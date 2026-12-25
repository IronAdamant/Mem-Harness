//! De-obfuscation and evaluation helpers for `PreToolUse` shell guards
//! (`C2-RT-6`, `C2-RT-8`):
//! - Windows `cmd.exe` `%var:~m,n%` / `%var:old=new%` expansion and `for %f in (...) do ...`
//! - PowerShell `-f` positional format-string evaluation (`"{0}{1}"`, `"{1}{0}"`, `"{0}/{1}"`)
//! - Python/Node inline-script reconstruction (`chr(N)`, `String.fromCharCode(...)`,
//!   `Buffer.from([...])`, `bytes([...])`, N-chunk `''.join([...])` / `[...].join('')`)
//! - Widened `open(..., mode)` write/modify mode detection.

use super::shell_lex::Tok;
pub(super) use super::shell_script_deobf::{has_open_write_mode, normalize_script_code};

/// Evaluate Windows `cmd.exe` variable operations (`%var:~m,n%` substring slice
/// and `%var:old=new%` case-insensitive replacement, `C2-RT-6`).
pub(super) fn eval_cmd_var_op(val: &str, op: &str) -> Option<String> {
    if let Some(sub) = op.strip_prefix('~') {
        let chars: Vec<char> = val.chars().collect();
        let len = chars.len() as isize;
        let (m_str, n_opt) = match sub.split_once(',') {
            Some((m, n)) => (m.trim(), Some(n.trim())),
            None => (sub.trim(), None),
        };
        let m: isize = m_str.parse().ok()?;
        let start = if m < 0 { (len + m).max(0) } else { m.min(len) } as usize;
        let end = match n_opt {
            None => chars.len(),
            Some(n_str) => {
                let n: isize = n_str.parse().ok()?;
                if n < 0 {
                    (len + n).max(start as isize).min(len) as usize
                } else {
                    (start + n as usize).min(chars.len())
                }
            }
        };
        return Some(chars[start..end].iter().collect());
    }
    if let Some((old, new)) = op.split_once('=') {
        if old.is_empty() {
            return None;
        }
        let low_val = val.to_ascii_lowercase();
        if let Some(pat) = old.strip_prefix('*') {
            if pat.is_empty() {
                return None;
            }
            let low_pat = pat.to_ascii_lowercase();
            return if let Some(pos) = low_val.find(&low_pat) {
                Some(format!("{new}{}", &val[pos + low_pat.len()..]))
            } else {
                Some(val.to_string())
            };
        }
        let low_old = old.to_ascii_lowercase();
        let mut out = String::with_capacity(val.len());
        let mut cur = 0usize;
        while let Some(rel) = low_val[cur..].find(&low_old) {
            out.push_str(&val[cur..cur + rel]);
            out.push_str(new);
            cur += rel + low_old.len();
        }
        out.push_str(&val[cur..]);
        return Some(out);
    }
    None
}

/// Evaluate POSIX `${var:m}` / `${var:m:n}` substring slicing.
pub(super) fn eval_posix_var_op(val: &str, op: &str) -> Option<String> {
    let chars: Vec<char> = val.chars().collect();
    let len = chars.len() as isize;
    let (m_str, n_opt) = match op.split_once(':') {
        Some((m, n)) => (m.trim(), Some(n.trim())),
        None => (op.trim(), None),
    };
    let m: isize = m_str.parse().ok()?;
    let start = if m < 0 { (len + m).max(0) } else { m.min(len) } as usize;
    let end = match n_opt {
        None => chars.len(),
        Some(n_str) => {
            let n: isize = n_str.parse().ok()?;
            if n < 0 {
                (len + n).max(start as isize).min(len) as usize
            } else {
                (start + n as usize).min(chars.len())
            }
        }
    };
    Some(chars[start..end].iter().collect())
}

fn parse_ps_format_placeholders(fmt: &str) -> Option<usize> {
    let bytes = fmt.as_bytes();
    let mut i = 0usize;
    let mut max_idx: Option<usize> = None;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                i += 2;
                continue;
            }
            if let Some(rel_end) = fmt[i + 1..].find('}') {
                let spec = &fmt[i + 1..i + 1 + rel_end];
                let num_part = spec.split([',', ':']).next().unwrap_or("").trim();
                if !num_part.is_empty() && num_part.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(idx) = num_part.parse::<usize>() {
                        if idx < 32 {
                            max_idx = Some(max_idx.map_or(idx, |m| m.max(idx)));
                        }
                    }
                }
                i += rel_end + 2;
                continue;
            }
        }
        i += 1;
    }
    max_idx
}

fn apply_ps_format(fmt: &str, operands: &[String]) -> Option<String> {
    let bytes = fmt.as_bytes();
    let mut out = String::with_capacity(fmt.len() + 32);
    let mut i = 0usize;
    let mut replaced = false;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if bytes.get(i + 1) == Some(&b'{') {
                out.push('{');
                i += 2;
                continue;
            }
            if let Some(rel_end) = fmt[i + 1..].find('}') {
                let spec = &fmt[i + 1..i + 1 + rel_end];
                let num_part = spec.split([',', ':']).next().unwrap_or("").trim();
                if let Ok(idx) = num_part.parse::<usize>() {
                    if let Some(val) = operands.get(idx) {
                        out.push_str(val);
                        replaced = true;
                        i += rel_end + 2;
                        continue;
                    }
                }
            }
        } else if bytes[i] == b'}' && bytes.get(i + 1) == Some(&b'}') {
            out.push('}');
            i += 2;
            continue;
        }
        let ch = fmt[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    replaced.then_some(out)
}

fn clean_ps_atom(raw: &str) -> String {
    raw.trim()
        .trim_matches(|c| matches!(c, '(' | ')' | '\'' | '"'))
        .to_string()
}

/// Evaluate PowerShell `-f` format-string expressions in `tokens`, taking only
/// the exact number of positional operands referenced by `{N}` placeholders so
/// trailing command arguments (e.g. `'pwned'` in `Set-Content ("{0}{1}" -f ...) 'pwned'`)
/// never corrupt the reconstructed path (`C2-RT-6`).
pub(super) fn eval_ps_format_tokens(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for k in 1..tokens.len() {
        if !tokens[k].trim().eq_ignore_ascii_case("-f") {
            continue;
        }
        let fmt = clean_ps_atom(&tokens[k - 1]);
        let Some(max_idx) = parse_ps_format_placeholders(&fmt) else {
            continue;
        };
        let need = max_idx + 1;
        let mut operands: Vec<String> = Vec::with_capacity(need);
        for tok in &tokens[k + 1..] {
            if operands.len() >= need {
                break;
            }
            let t = tok.trim();
            if t.starts_with('-') && t.len() > 1 && t.as_bytes()[1].is_ascii_alphabetic() {
                break;
            }
            for part in t.split(',') {
                if operands.len() >= need {
                    break;
                }
                let p = clean_ps_atom(part);
                if !p.is_empty() || t.contains(',') {
                    operands.push(p);
                }
            }
        }
        if let Some(rendered) = apply_ps_format(&fmt, &operands) {
            out.push(rendered);
        }
    }
    out
}

/// Expand Windows `cmd.exe` `for [/r [dir] | /f [opts] | /d | /l] %f in (items...) do <cmd>`
/// into concrete commands substituting `%f` (and `%~...f` modifiers) with each item (`C2-RT-6`).
pub(super) fn expand_cmd_for_loop(rest: &[Tok]) -> Option<String> {
    let in_pos = rest
        .iter()
        .position(|t| t.text.trim().eq_ignore_ascii_case("in"))?;
    if in_pos == 0 {
        return None;
    }
    let do_pos = rest[in_pos + 1..]
        .iter()
        .position(|t| t.text.trim().eq_ignore_ascii_case("do"))
        .map(|rel| in_pos + 1 + rel)?;
    let var_tok = rest[in_pos - 1].text.trim();
    if !var_tok.starts_with('%') {
        return None;
    }
    let var_char = var_tok.chars().last()?;
    let mut items: Vec<String> = rest[in_pos + 1..do_pos]
        .iter()
        .map(|t| t.text.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    // If `for /r <dir>` was specified, include `<dir>` and `<dir>\<item>` targets too.
    if let Some(r_pos) = rest[..in_pos - 1]
        .iter()
        .position(|t| t.text.trim().eq_ignore_ascii_case("/r"))
    {
        if r_pos + 1 < in_pos - 1 {
            let root = rest[r_pos + 1].text.trim();
            if !root.is_empty() && !root.starts_with('/') {
                let prefixed: Vec<String> =
                    items.iter().map(|it| format!("{root}\\{it}")).collect();
                items.push(root.to_string());
                items.extend(prefixed);
            }
        }
    }
    if items.is_empty() {
        return None;
    }
    let body = &rest[do_pos + 1..];
    if body.is_empty() {
        return None;
    }
    let mut expanded_cmds = Vec::new();
    for item in items.iter().take(16) {
        let mut parts = Vec::with_capacity(body.len());
        for tok in body {
            parts.push(substitute_cmd_for_var(&tok.text, var_tok, var_char, item));
        }
        expanded_cmds.push(parts.join(" "));
    }
    Some(expanded_cmds.join(" ; "))
}

fn substitute_cmd_for_var(text: &str, var_tok: &str, var_char: char, item: &str) -> String {
    let mut out = text.replace(var_tok, item);
    // Also substitute `%~f`, `%~nf`, `%~ff`, `%%~f`, etc.
    for prefix in ["%%~", "%~"] {
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].find(prefix) {
            let start = search_from + rel;
            let after = start + prefix.len();
            let mut end = after;
            let bytes = out.as_bytes();
            while end < bytes.len()
                && matches!(
                    bytes[end].to_ascii_lowercase(),
                    b'f' | b'd' | b'p' | b'n' | b'x' | b's' | b'a' | b't' | b'z'
                )
            {
                if bytes[end] == var_char as u8 {
                    let cand_end = end + 1;
                    out.replace_range(start..cand_end, item);
                    search_from = start + item.len();
                    end = usize::MAX;
                    break;
                }
                end += 1;
            }
            if end != usize::MAX {
                search_from = after;
            }
        }
    }
    out
}
