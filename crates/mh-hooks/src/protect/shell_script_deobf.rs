//! Inline Python/Node script de-obfuscation (`chr(N)`, `String.fromCharCode`,
//! `Buffer.from`, `bytes`, N-chunk `.join`) and widened `open(..., mode)`
//! write-mode detection extracted from [`super::shell_deobf`] (`C2-RT-6`, `C2-RT-8`).

use super::shell_vars::collapse_string_concat;

/// Detect ANY write/modify file-open mode in Python/Node/Ruby/PHP `open(...)` /
/// `openSync(...)` / `fopen(...)` calls (`w`, `a`, `x`, `+`, `wt`, `wb`, `r+`,
/// `r+b`, `a+`, `x+`, `wx`, `mode='wt'`, etc., `C2-RT-6`).
pub(super) fn has_open_write_mode(code_low: &str) -> bool {
    if !(code_low.contains("open(")
        || code_low.contains("opensync(")
        || code_low.contains("fopen(")
        || code_low.contains("sysopen("))
    {
        return false;
    }
    let bytes = code_low.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b',' || b == b'=' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if code_low[j..].starts_with("mode") || code_low[j..].starts_with("flags") {
                if let Some(eq_rel) = code_low[j..].find('=') {
                    j += eq_rel + 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                }
            }
            if matches!(bytes.get(j), Some(b'\'' | b'"')) {
                let q = bytes[j];
                let start = j + 1;
                if let Some(end_rel) = bytes[start..].iter().position(|&c| c == q) {
                    let mode = &code_low[start..start + end_rel];
                    if is_write_file_mode(mode) {
                        return true;
                    }
                    i = start + end_rel + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    false
}

fn is_write_file_mode(mode: &str) -> bool {
    if mode.is_empty() || mode.len() > 5 {
        return false;
    }
    let all_mode_chars = mode.bytes().all(|b| {
        matches!(
            b,
            b'r' | b'w' | b'a' | b'x' | b'+' | b'b' | b't' | b'u' | b's'
        )
    });
    let mutating = mode.bytes().any(|b| matches!(b, b'w' | b'a' | b'x' | b'+'));
    all_mode_chars && mutating
}

fn quote_lit(s: &str) -> String {
    if !s.contains('\'') {
        format!("'{s}'")
    } else if !s.contains('"') {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\'', ""))
    }
}

fn parse_int_codepoint(tok: &str) -> Option<u32> {
    let t = tok.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if let Some(oct) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        u32::from_str_radix(oct, 8).ok()
    } else {
        t.parse::<u32>().ok()
    }
}

fn parse_codepoints_csv(inner: &str) -> Option<String> {
    let mut out = String::new();
    let mut count = 0usize;
    for part in inner.split(',') {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        let cp = parse_int_codepoint(t)?;
        let ch = char::from_u32(cp)?;
        out.push(ch);
        count += 1;
        if count > 512 {
            return None;
        }
    }
    (count > 0).then_some(out)
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut in_q: Option<u8> = None;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_q {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                in_q = None;
            }
        } else if b == b'\'' || b == b'"' {
            in_q = Some(b);
        } else if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn replace_char_constructors(input: &str) -> String {
    let low = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        let rest_low = &low[i..];
        let left_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if left_ok {
            if rest_low.starts_with("chr(") {
                if let Some(close) = find_matching_paren(input, i + 3) {
                    if let Some(decoded) = parse_codepoints_csv(&input[i + 4..close]) {
                        out.push_str(&quote_lit(&decoded));
                        i = close + 1;
                        continue;
                    }
                }
            }
            for pfx in ["string.fromcharcode(", "string.fromcodepoint("] {
                if rest_low.starts_with(pfx) {
                    if let Some(close) = find_matching_paren(input, i + pfx.len() - 1) {
                        if let Some(decoded) = parse_codepoints_csv(&input[i + pfx.len()..close]) {
                            out.push_str(&quote_lit(&decoded));
                            i = close + 1;
                            continue;
                        }
                    }
                }
            }
            for pfx in ["buffer.from(", "bytes(", "bytearray("] {
                if rest_low.starts_with(pfx) {
                    if let Some(close) = find_matching_paren(input, i + pfx.len() - 1) {
                        let inner = input[i + pfx.len()..close].trim();
                        if let Some(arr) = inner.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
                        {
                            if let Some(decoded) = parse_codepoints_csv(arr) {
                                let mut next_i = close + 1;
                                for tail in [".tostring(", ".decode("] {
                                    if low[next_i..].starts_with(tail) {
                                        if let Some(t_close) =
                                            find_matching_paren(input, next_i + tail.len() - 1)
                                        {
                                            next_i = t_close + 1;
                                            break;
                                        }
                                    }
                                }
                                out.push_str(&quote_lit(&decoded));
                                i = next_i;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn parse_quoted_lit_at(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    let q = *bytes.get(start)?;
    if q != b'\'' && q != b'"' {
        return None;
    }
    let mut out = String::new();
    let mut i = start + 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let nxt = bytes[i + 1];
            if nxt == b'x' {
                if let Some(hex) = s.get(i + 2..i + 4) {
                    if let Ok(v) = u8::from_str_radix(hex, 16) {
                        out.push(v as char);
                        i += 4;
                        continue;
                    }
                }
            }
            if nxt == b'u' {
                if let Some(hex) = s.get(i + 2..i + 6) {
                    if let Ok(v) = u32::from_str_radix(hex, 16) {
                        if let Some(ch) = char::from_u32(v) {
                            out.push(ch);
                            i += 6;
                            continue;
                        }
                    }
                }
            }
            let ch = s[i + 1..].chars().next().unwrap();
            out.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        if b == q {
            return Some((out, i + 1));
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn parse_lit_list(s: &str, open_idx: usize, close_ch: u8) -> Option<(Vec<String>, usize)> {
    let bytes = s.as_bytes();
    let mut i = open_idx + 1;
    let mut items = Vec::new();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&close_ch) {
            return (!items.is_empty()).then_some((items, i + 1));
        }
        let (lit, next_i) = parse_quoted_lit_at(s, i)?;
        items.push(lit);
        i = next_i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b',') {
            i += 1;
        } else if bytes.get(i) == Some(&close_ch) {
            return Some((items, i + 1));
        } else {
            return None;
        }
    }
}

fn replace_join_calls(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\'' || bytes[i] == b'"' {
            if let Some((sep, after_lit)) = parse_quoted_lit_at(input, i) {
                if input[after_lit..].starts_with(".join(") {
                    let mut p = after_lit + ".join(".len();
                    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    let close_ch = match bytes.get(p) {
                        Some(b'[') => Some(b']'),
                        Some(b'(') => Some(b')'),
                        _ => None,
                    };
                    if let Some(cc) = close_ch {
                        if let Some((items, after_list)) = parse_lit_list(input, p, cc) {
                            let mut q = after_list;
                            while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                                q += 1;
                            }
                            if bytes.get(q) == Some(&b')') {
                                out.push_str(&quote_lit(&items.join(&sep)));
                                i = q + 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        if bytes[i] == b'[' {
            if let Some((items, after_list)) = parse_lit_list(input, i, b']') {
                if input[after_list..].starts_with(".join(") {
                    let mut p = after_list + ".join(".len();
                    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                        p += 1;
                    }
                    if bytes.get(p) == Some(&b')') {
                        out.push_str(&quote_lit(&items.join(",")));
                        i = p + 1;
                        continue;
                    }
                    if let Some((sep, after_sep)) = parse_quoted_lit_at(input, p) {
                        let mut q = after_sep;
                        while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                            q += 1;
                        }
                        if bytes.get(q) == Some(&b')') {
                            out.push_str(&quote_lit(&items.join(&sep)));
                            i = q + 1;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Reconstruct obfuscated string literals inside inline Python/Node scripts:
/// `chr(N)`, `String.fromCharCode(...)`, `Buffer.from([...])`, `bytes([...])`,
/// `'a' + 'b'` concat, and N-chunk `''.join([...])` / `[...].join('')` (`C2-RT-6`, `C2-RT-8`).
pub(super) fn normalize_script_code(code: &str) -> String {
    let mut cur = code.to_string();
    for _ in 0..4 {
        let step1 = replace_char_constructors(&cur);
        let step2 = replace_join_calls(&step1);
        let step3 = collapse_string_concat(&step2);
        let step4 = replace_join_calls(&step3);
        if step4 == cur {
            break;
        }
        cur = step4;
    }
    cur
}
