//! High-confidence secret redaction, untrusted-output sanitization, and recall
//! frontmatter normalization (`C1-RT-11`, `C1-RT-12`, `C1-E2E-8`, `MR2-S-11`, `MR2-L-7`).
//!
//! Kept outside `crates/mh-core/src/velum/` so embedded `Velum 0.3.6` stays
//! byte-for-byte verbatim with upstream `Velum`.

use mh_json::Value;

#[path = "redact_scan.rs"]
mod redact_scan;

use redact_scan::{match_token_at, scan_pem_spans, scan_url_cred_spans, Span};

/// Projection of `raw` with Unicode 15.1.0 invisible characters (and literal
/// JSON `\uXXXX` / `\\uXXXX` escapes of invisible code points) stripped while
/// mapping every clean byte index back to its exact byte index in `raw` (`C2-RT-11`).
struct CleanView<'a> {
    raw: &'a str,
    clean: Option<String>,
    raw_byte_of: Vec<usize>,
}

fn parse_escaped_invisible(bytes: &[u8], i: usize) -> Option<usize> {
    let rest = &bytes[i..];
    let (prefix_len, hex_slice) = if rest.len() >= 7
        && rest[0] == b'\\'
        && rest[1] == b'\\'
        && rest[2].eq_ignore_ascii_case(&b'u')
    {
        (7, &rest[3..7])
    } else if rest.len() >= 6 && rest[0] == b'\\' && rest[1].eq_ignore_ascii_case(&b'u') {
        (6, &rest[2..6])
    } else {
        return None;
    };
    let hex_str = std::str::from_utf8(hex_slice).ok()?;
    let cp = u32::from_str_radix(hex_str, 16).ok()?;
    let ch = char::from_u32(cp)?;
    crate::velum::unicode::is_invisible(ch).then_some(prefix_len)
}

impl<'a> CleanView<'a> {
    fn new(raw: &'a str) -> Self {
        let needs_clean = raw.chars().any(crate::velum::unicode::is_invisible)
            || raw.contains("\\u")
            || raw.contains("\\U");
        if !needs_clean {
            return Self {
                raw,
                clean: None,
                raw_byte_of: Vec::new(),
            };
        }
        let bytes = raw.as_bytes();
        let mut clean = String::with_capacity(raw.len());
        let mut raw_byte_of = Vec::with_capacity(raw.len());
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                if let Some(skip) = parse_escaped_invisible(bytes, i) {
                    i += skip;
                    continue;
                }
            }
            let ch = raw[i..].chars().next().unwrap();
            let ch_len = ch.len_utf8();
            if !crate::velum::unicode::is_invisible(ch) {
                clean.push(ch);
                for k in 0..ch_len {
                    raw_byte_of.push(i + k);
                }
            }
            i += ch_len;
        }
        if clean.len() == raw.len() {
            Self {
                raw,
                clean: None,
                raw_byte_of: Vec::new(),
            }
        } else {
            Self {
                raw,
                clean: Some(clean),
                raw_byte_of,
            }
        }
    }

    fn text(&self) -> &str {
        self.clean.as_deref().unwrap_or(self.raw)
    }

    fn map_span(&self, sp: Span) -> Span {
        if self.clean.is_none() || sp.start >= sp.end {
            return sp;
        }
        let raw_start = self.raw_byte_of[sp.start];
        let raw_end = self.raw_byte_of[sp.end - 1] + 1;
        Span {
            start: raw_start,
            end: raw_end,
            rule: sp.rule,
        }
    }
}

/// Redact high-confidence secrets (`ghp_`, `sk-proj-`, `sk-`, `AKIA[A-Z0-9]{16}`,
/// PEM private keys, URL credentials including `\u0040`/`\u003a` escapes, and
/// Unicode 15.1.0 invisible-character split secrets) in linear time (`C2-RT-11`).
pub fn redact_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let view = CleanView::new(input);
    let scan = view.text();
    let mut clean_spans: Vec<Span> = Vec::new();
    scan_pem_spans(scan, &mut clean_spans);
    scan_url_cred_spans(scan, &mut clean_spans);
    let bytes = scan.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(sp) = match_token_at(bytes, i) {
            i = sp.end;
            clean_spans.push(sp);
        } else {
            i += 1;
        }
    }
    if clean_spans.is_empty() {
        return input.to_string();
    }
    let mut spans: Vec<Span> = clean_spans.into_iter().map(|s| view.map_span(s)).collect();
    spans.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    let mut merged: Vec<Span> = Vec::with_capacity(spans.len());
    for sp in spans {
        if let Some(last) = merged.last() {
            if sp.start < last.end {
                continue;
            }
        }
        merged.push(sp);
    }
    let mut out = String::with_capacity(input.len());
    let mut cur = 0usize;
    for sp in merged {
        out.push_str(&input[cur..sp.start]);
        out.push_str("[REDACTED:");
        out.push_str(sp.rule);
        out.push(']');
        cur = sp.end;
    }
    out.push_str(&input[cur..]);
    out
}

/// Redact high-confidence secrets AND defang prompt-injection sentinels
/// (`<system>`, `<instructions>`, `<untrusted_source`, `<tool_output>`) plus
/// raw `<stored-data>` breakout tags for untrusted facade/brief strings
/// (`C1-RT-11`, `C1-RT-12`, `C2-RT-10`, `C2-RT-11`).
pub fn sanitize_untrusted_text(input: &str) -> String {
    let redacted = redact_secrets(input);
    crate::text::neutralize_untrusted_inline(&redacted)
}

/// Recursively sanitize every string value inside a JSON [`Value`] tree.
pub fn sanitize_json_strings(v: Value) -> Value {
    match v {
        Value::Str(s) => Value::Str(sanitize_untrusted_text(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(sanitize_json_strings).collect()),
        Value::Object(pairs) => Value::Object(
            pairs
                .into_iter()
                .map(|(k, val)| (k, sanitize_json_strings(val)))
                .collect(),
        ),
        other => other,
    }
}

/// Sanitize a backend passthrough text string: redacts secrets (including
/// invisible-char splits and `\u0040`/`\u003a` URL creds) and defangs prompt
/// sentinels (`<tool_output>`, `<system>`, `<instructions>`, `<untrusted_source>`)
/// plus embedded `<stored-data>`/`</stored-data>` tags on BOTH fenced and
/// unfenced responses, while preserving a single intentional outer
/// `<stored-data>\n...\n</stored-data>` wrapper (even with trailing `\r`/`\n`)
/// emitted by sibling backends (`C2-RT-10`, `C2-RT-11`, `MR2-S-11`, `MR2-L-7`).
pub fn sanitize_passthrough_text(input: &str) -> String {
    let trimmed = input.trim_end_matches(['\r', '\n']);
    let trailing = &input[trimmed.len()..];
    let fenced_inner = trimmed
        .strip_prefix("<stored-data>\n")
        .and_then(|s| s.strip_suffix("\n</stored-data>"))
        .or_else(|| {
            trimmed
                .strip_prefix("<stored-data>\r\n")
                .and_then(|s| s.strip_suffix("\r\n</stored-data>"))
        });
    if let Some(inner) = fenced_inner {
        let clean = crate::velum::fence::defang_stored_data(
            &crate::velum::fence::defang_prompt_sentinels(&redact_secrets(inner)),
        );
        return format!("<stored-data>\n{clean}\n</stored-data>{trailing}");
    }
    crate::velum::fence::defang_stored_data(&crate::velum::fence::defang_prompt_sentinels(
        &redact_secrets(input),
    ))
}

/// Recursively apply [`sanitize_passthrough_text`] to every string inside a
/// proxied backend `Reply::Result(Value)` (`C2-RT-10`, `C2-RT-11`).
pub fn sanitize_passthrough_json(v: Value) -> Value {
    match v {
        Value::Str(s) => Value::Str(sanitize_passthrough_text(&s)),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(sanitize_passthrough_json).collect())
        }
        Value::Object(pairs) => Value::Object(
            pairs
                .into_iter()
                .map(|(k, val)| (k, sanitize_passthrough_json(val)))
                .collect(),
        ),
        other => other,
    }
}

#[path = "redact_recall.rs"]
mod redact_recall;
pub use redact_recall::{normalize_recall_summary, recall_dedup_key};

#[cfg(test)]
#[path = "redact_tests.rs"]
mod tests;
