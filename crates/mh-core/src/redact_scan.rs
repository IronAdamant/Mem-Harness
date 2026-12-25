//! Linear-time secret pattern scanners (PEM private keys, URL credentials,
//! cloud/provider tokens) and invisible-character projection (`C2-RT-11`, `MR2-S-11`).

#[derive(Clone, Copy, Debug)]
pub(super) struct Span {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) rule: &'static str,
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_left_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0 || !is_ident_byte(bytes[i - 1])
}

fn is_left_boundary_no_dash(bytes: &[u8], i: usize) -> bool {
    i == 0 || !(is_ident_byte(bytes[i - 1]) || bytes[i - 1] == b'-')
}

fn is_right_ident_boundary(bytes: &[u8], end: usize) -> bool {
    end >= bytes.len() || !is_ident_byte(bytes[end])
}

fn is_b64url(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn scan_while(bytes: &[u8], mut i: usize, pred: fn(u8) -> bool) -> usize {
    while i < bytes.len() && pred(bytes[i]) {
        i += 1;
    }
    i
}

fn is_repeated(slice: &[u8]) -> bool {
    slice
        .first()
        .is_some_and(|&f| slice.iter().all(|&b| b == f))
}

fn find_unescaped_quote(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut bs = 0usize;
            let mut j = i;
            while j > from && bytes[j - 1] == b'\\' {
                bs += 1;
                j -= 1;
            }
            if bs % 2 == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Match a raw (`\r\n`, `\n`, `\r`) or JSON-escaped (`\r\n`, `\n`, `\\r\\n`, `\\n`)
/// line break at `pos` within `..limit`, returning its byte length.
fn pem_linebreak_len(bytes: &[u8], pos: usize, limit: usize) -> usize {
    let rest = &bytes[pos..limit];
    if rest.starts_with(b"\r\n") {
        return 2;
    }
    if rest.starts_with(b"\n") || rest.starts_with(b"\r") {
        return 1;
    }
    if rest.starts_with(b"\\\\r\\\\n") {
        return 6;
    }
    if rest.starts_with(b"\\r\\n") {
        return 4;
    }
    if rest.starts_with(b"\\\\n") || rest.starts_with(b"\\\\r") {
        return 3;
    }
    if rest.starts_with(b"\\n") || rest.starts_with(b"\\r") {
        return 2;
    }
    0
}

fn next_pem_line(input: &str, from: usize, limit: usize) -> (&str, usize, usize) {
    let bytes = input.as_bytes();
    let mut i = from;
    while i < limit {
        let lb = pem_linebreak_len(bytes, i, limit);
        if lb > 0 {
            return (&input[from..i], i, i + lb);
        }
        i += 1;
    }
    (&input[from..limit], limit, limit)
}

fn is_pem_header_line(line: &str) -> bool {
    let low = line.trim().to_ascii_lowercase();
    [
        "proc-type:",
        "dek-info:",
        "content-domain:",
        "originator-id:",
        "mic-info:",
    ]
    .iter()
    .any(|p| low.starts_with(p))
}

fn is_pem_base64_line(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty()
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
}

/// Bound a truncated PEM scan to consecutive PEM header / base64 lines within
/// `hdr_end..limit`, never consuming unrelated plain-text/markdown prose to EOF
/// while keeping JSON strings bounded before unescaped `"` (`MR2-S-11`, `C2-RT-11`).
fn scan_truncated_pem_end(input: &str, hdr_end: usize, limit: usize) -> usize {
    let bytes = input.as_bytes();
    let mut pos = hdr_end;
    let first_lb = pem_linebreak_len(bytes, pos, limit);
    if first_lb == 0 {
        // Inline base64 right after header on the same line (bounded to token).
        let (line, line_end, _) = next_pem_line(input, pos, limit);
        if is_pem_base64_line(line) {
            return line_end;
        }
        return hdr_end;
    }
    pos += first_lb;
    let mut body_end = hdr_end;
    let mut saw_pem_header = false;
    let mut used_header_gap = false;

    while pos < limit {
        let (line, line_end, next_pos) = next_pem_line(input, pos, limit);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if saw_pem_header && !used_header_gap && next_pos < limit {
                let (peek_line, _, _) = next_pem_line(input, next_pos, limit);
                if is_pem_base64_line(peek_line) {
                    used_header_gap = true;
                    pos = next_pos;
                    continue;
                }
            }
            break;
        }
        if is_pem_header_line(trimmed) {
            saw_pem_header = true;
            body_end = line_end;
            pos = next_pos;
            continue;
        }
        if trimmed.starts_with("-----END") {
            body_end = line_end;
            break;
        }
        if is_pem_base64_line(trimmed) {
            body_end = line_end;
            pos = next_pos;
            continue;
        }
        break;
    }
    body_end
}

pub(super) fn scan_pem_spans(input: &str, out: &mut Vec<Span>) {
    let mut pos = 0usize;
    while let Some(rel) = input[pos..].find("-----BEGIN ") {
        let start = pos + rel;
        let after_begin = &input[start + 11..];
        let Some(close_rel) = after_begin.find("-----") else {
            break;
        };
        let label = &after_begin[..close_rel];
        let hdr_end = start + 11 + close_rel + 5;
        let is_priv = label.contains("PRIVATE KEY")
            && label
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ');
        if !is_priv {
            pos = hdr_end;
            continue;
        }
        let end_marker = format!("-----END {label}-----");
        // Stop before an unescaped `"` so a truncated PEM embedded inside a JSON
        // string never consumes closing JSON delimiters (`"`, `}`, `]`) (`C2-RT-11`).
        let limit = find_unescaped_quote(input, hdr_end).unwrap_or(input.len());
        let end = if let Some(end_rel) = input[hdr_end..limit].find(&end_marker) {
            hdr_end + end_rel + end_marker.len()
        } else {
            scan_truncated_pem_end(input, hdr_end, limit)
        };
        out.push(Span {
            start,
            end,
            rule: "pem_private_key",
        });
        pos = end;
    }
}

fn match_escaped_delim(bytes: &[u8], i: usize, hex4: &[u8; 4]) -> Option<usize> {
    let rest = &bytes[i..];
    if rest.len() >= 7
        && rest[0] == b'\\'
        && rest[1] == b'\\'
        && rest[2].eq_ignore_ascii_case(&b'u')
        && rest[3..7].eq_ignore_ascii_case(hex4)
    {
        return Some(7);
    }
    if rest.len() >= 6
        && rest[0] == b'\\'
        && rest[1].eq_ignore_ascii_case(&b'u')
        && rest[2..6].eq_ignore_ascii_case(hex4)
    {
        return Some(6);
    }
    None
}

pub(super) fn scan_url_cred_spans(input: &str, out: &mut Vec<Span>) {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = input[pos..].find("://") {
        let auth_start = pos + rel + 3;
        let mut s_start = pos + rel;
        while s_start > 0
            && (bytes[s_start - 1].is_ascii_alphanumeric()
                || matches!(bytes[s_start - 1], b'+' | b'-' | b'.'))
        {
            s_start -= 1;
        }
        let scheme = &input[s_start..pos + rel];
        if scheme.is_empty() || !scheme.as_bytes()[0].is_ascii_alphabetic() {
            pos = auth_start;
            continue;
        }
        let mut end = auth_start;
        let mut at_pos: Option<(usize, usize)> = None;
        let mut colon_pos: Option<(usize, usize)> = None;
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'/' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b')' | b']'
                )
            {
                break;
            }
            if colon_pos.is_none() {
                if b == b':' {
                    colon_pos = Some((end, 1));
                    end += 1;
                    continue;
                }
                if let Some(len) = match_escaped_delim(bytes, end, b"003a") {
                    colon_pos = Some((end, len));
                    end += len;
                    continue;
                }
            }
            if b == b'@' {
                at_pos = Some((end, 1));
                break;
            }
            if let Some(len) = match_escaped_delim(bytes, end, b"0040") {
                at_pos = Some((end, len));
                break;
            }
            end += 1;
        }
        if let (Some((c, c_len)), Some((at, at_len))) = (colon_pos, at_pos) {
            let user = &input[auth_start..c];
            let pass = &input[c + c_len..at];
            if !user.is_empty()
                && !pass.is_empty()
                && !pass.starts_with("[REDACTED")
                && !user.starts_with("[REDACTED")
            {
                out.push(Span {
                    start: auth_start,
                    end: at,
                    rule: "url_credentials",
                });
                pos = at + at_len;
                continue;
            }
        }
        pos = auth_start;
    }
}

pub(super) fn match_token_at(bytes: &[u8], i: usize) -> Option<Span> {
    let s = &bytes[i..];

    // AWS Access Key ID: AKIA/ASIA/ABIA/ACCA + 16 [A-Z0-9] (`C1-RT-12`).
    if is_left_boundary(bytes, i) && i + 20 <= bytes.len() {
        let pfx = &s[..4];
        if (pfx == b"AKIA" || pfx == b"ASIA" || pfx == b"ABIA" || pfx == b"ACCA")
            && s[4..20]
                .iter()
                .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && is_right_ident_boundary(bytes, i + 20)
            && !is_repeated(&s[4..20])
        {
            return Some(Span {
                start: i,
                end: i + 20,
                rule: "aws_access_key",
            });
        }
    }

    // GitHub tokens: ghp_/gho_/ghu_/ghs_/ghr_/github_pat_
    if is_left_boundary(bytes, i) {
        let pfx_len = if s.starts_with(b"github_pat_") {
            Some(11)
        } else if s.starts_with(b"ghp_")
            || s.starts_with(b"gho_")
            || s.starts_with(b"ghu_")
            || s.starts_with(b"ghs_")
            || s.starts_with(b"ghr_")
        {
            Some(4)
        } else {
            None
        };
        if let Some(plen) = pfx_len {
            let end = scan_while(bytes, i + plen, is_ident_byte);
            let body = &bytes[i + plen..end];
            if body.len() >= 16 && !is_repeated(body) {
                return Some(Span {
                    start: i,
                    end,
                    rule: "github_token",
                });
            }
        }
    }

    // Anthropic & OpenAI keys: sk-ant-, sk-proj-, sk-svcacct-, sk-admin-, sk-None-, sk-
    if is_left_boundary_no_dash(bytes, i) && s.starts_with(b"sk-") {
        for (pfx, rule, min_len) in [
            (&b"sk-ant-"[..], "anthropic_key", 16usize),
            (&b"sk-proj-"[..], "openai_key", 16usize),
            (&b"sk-svcacct-"[..], "openai_key", 16usize),
            (&b"sk-admin-"[..], "openai_key", 16usize),
            (&b"sk-None-"[..], "openai_key", 16usize),
            (&b"sk-"[..], "openai_key", 20usize),
        ] {
            if s.starts_with(pfx) {
                let end = scan_while(bytes, i + pfx.len(), is_b64url);
                let body = &bytes[i + pfx.len()..end];
                if body.len() >= min_len && !is_repeated(body) {
                    return Some(Span {
                        start: i,
                        end,
                        rule,
                    });
                }
                break;
            }
        }
    }

    // GitLab PAT, Slack tokens, Stripe keys, Google API key, HuggingFace token.
    if is_left_boundary_no_dash(bytes, i) && s.starts_with(b"glpat-") {
        let end = scan_while(bytes, i + 6, is_b64url);
        if end - (i + 6) >= 16 && !is_repeated(&bytes[i + 6..end]) {
            return Some(Span {
                start: i,
                end,
                rule: "gitlab_pat",
            });
        }
    }
    if is_left_boundary_no_dash(bytes, i)
        && (s.starts_with(b"xoxb-")
            || s.starts_with(b"xoxp-")
            || s.starts_with(b"xoxa-")
            || s.starts_with(b"xoxr-")
            || s.starts_with(b"xoxs-")
            || s.starts_with(b"xapp-"))
    {
        let end = scan_while(bytes, i + 5, |b| b.is_ascii_alphanumeric() || b == b'-');
        if end - (i + 5) >= 16 && !is_repeated(&bytes[i + 5..end]) {
            return Some(Span {
                start: i,
                end,
                rule: "slack_token",
            });
        }
    }
    if is_left_boundary(bytes, i) {
        for (pfx, rule, min_len) in [
            (&b"sk_live_"[..], "stripe_key", 16usize),
            (&b"rk_live_"[..], "stripe_key", 16usize),
            (&b"whsec_"[..], "stripe_key", 16usize),
            (&b"hf_"[..], "huggingface_token", 20usize),
        ] {
            if s.starts_with(pfx) {
                let end = scan_while(bytes, i + pfx.len(), |b| b.is_ascii_alphanumeric());
                if end - (i + pfx.len()) >= min_len
                    && !is_repeated(&bytes[i + pfx.len()..end])
                    && is_right_ident_boundary(bytes, end)
                {
                    return Some(Span {
                        start: i,
                        end,
                        rule,
                    });
                }
            }
        }
        if s.starts_with(b"AIza")
            && i + 39 <= bytes.len()
            && s[4..39].iter().all(|&b| is_b64url(b))
            && (i + 39 >= bytes.len() || !is_b64url(bytes[i + 39]))
        {
            return Some(Span {
                start: i,
                end: i + 39,
                rule: "google_api_key",
            });
        }
    }

    None
}
