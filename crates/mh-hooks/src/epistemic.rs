//! Coupling-Zone Pre-Action Epistemic Gate (Idea 1.14).
//!
//! - `R0` (Green Zone): skips constitution citation checks completely (0 token tax).
//! - `R1` / `R2` (Yellow / Red Zone): verifies at `SubagentStop` that the
//!   worker's hand-back report cites demand-paged `#L<start>-L<end>` line spans
//!   or Relatum `#<section>` slugs.

use mh_json::Value;
use std::path::Path;

/// Determine the active Coupling-Zone risk tier (`R0`, `R1`, or `R2`).
pub fn active_risk_tier(project: &Path, harness: Option<&Path>, v: &Value) -> String {
    for key in ["risk_tier", "riskTier", "coupling_zone", "couplingZone"] {
        if let Some(raw) = v.get(key).and_then(Value::as_str).map(str::trim) {
            match raw.to_ascii_uppercase().as_str() {
                "R0" | "GREEN" => return "R0".into(),
                "R1" | "YELLOW" => return "R1".into(),
                "R2" | "RED" => return "R2".into(),
                _ => {}
            }
        }
    }
    if let Some(vc) = crate::gates::load_verification_contract(project, harness, Some(v)) {
        return vc.risk_tier;
    }
    "R0".into()
}

fn is_doc_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/' | b'\\')
}

fn is_frag_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')
}

/// Parse a valid 1-based `#L<start>` or `#L<start>-L<end>` / `#L<start>-<end>` fragment.
fn is_valid_line_span_fragment(frag: &str) -> bool {
    let Some(after_l) = frag.strip_prefix('L') else {
        return false;
    };
    let start_len = after_l.bytes().take_while(u8::is_ascii_digit).count();
    if start_len == 0 {
        return false;
    }
    let Ok(start) = after_l[..start_len].parse::<usize>() else {
        return false;
    };
    if start == 0 {
        return false;
    }
    let tail = &after_l[start_len..];
    if tail.is_empty() {
        return true;
    }
    let end_digits = tail
        .strip_prefix("-L")
        .or_else(|| tail.strip_prefix('-'))
        .unwrap_or("");
    if end_digits.is_empty() || !end_digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    end_digits.parse::<usize>().is_ok_and(|end| end >= start)
}

const WEB_TLDS: &[&str] = &[
    "com", "org", "net", "io", "dev", "app", "co", "edu", "gov", "mil", "int", "xyz", "ai", "uk",
    "de", "jp", "fr", "ca", "au",
];

const DOC_EXTS: &[&str] = &["md", "markdown", "mdx", "rst", "txt", "adoc", "spec"];

const KNOWN_RELATUM_PREFIXES: &[&str] = &[
    "_shared",
    "relatum",
    "constitution",
    "invariants",
    "laws",
    "spec",
    "specs",
    "docs",
    "doc",
    "adr",
    "rfc",
    "rules",
    "handbook",
    "playbook",
];

const KNOWN_RELATUM_ID_PREFIXES: &[&str] = &["r", "adr", "rfc", "spec", "rule", "law", "dp"];

fn has_web_tld(seg: &str) -> bool {
    seg.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && WEB_TLDS.contains(&ext.to_ascii_lowercase().as_str())
    })
}

fn is_url_context(text: &str, doc_start: usize, hash_pos: usize, doc: &str) -> (bool, bool) {
    if doc.starts_with("//") || doc.to_ascii_lowercase().starts_with("www.") {
        return (true, false);
    }
    // Scan back to the enclosing token boundary to catch query-string URLs
    // such as `https://example.com/page?a=foo/bar#top`.
    let bytes = text.as_bytes();
    let mut tok_start = doc_start;
    while tok_start > 0 {
        let b = bytes[tok_start - 1];
        if b.is_ascii_whitespace() || matches!(b, b'(' | b'[' | b'<' | b'"' | b'\'' | b'`') {
            break;
        }
        tok_start -= 1;
    }
    let token_prefix = &text[tok_start..hash_pos];
    if token_prefix.contains("://") || token_prefix.to_ascii_lowercase().starts_with("www.") {
        return (true, false);
    }
    if doc_start > 0 && bytes[doc_start - 1] == b':' {
        let mut s = doc_start - 1;
        while s > 0 {
            let c = bytes[s - 1];
            if c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.') {
                s -= 1;
            } else {
                break;
            }
        }
        let scheme = text[s..doc_start - 1].to_ascii_lowercase();
        if scheme == "relatum" {
            return (false, true);
        }
        // Preserve Windows drive prefixes like `C:\repo\docs\a.md#L10`.
        let is_win_drive = scheme.len() == 1
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && (doc.starts_with('/') || doc.starts_with('\\'));
        if !is_win_drive && !scheme.is_empty() {
            return (true, false);
        }
    }
    (false, false)
}

fn is_path_doc(doc: &str) -> bool {
    let norm = doc.replace('\\', "/");
    let Some((first, rest)) = norm.split_once('/') else {
        return false;
    };
    if rest.is_empty() || rest.ends_with('/') {
        return false;
    }
    let first_low = first.to_ascii_lowercase();
    if first_low == "localhost" || has_web_tld(first) {
        return false;
    }
    !first.is_empty() || norm.starts_with("./") || norm.starts_with('/')
}

fn is_file_with_ext(doc: &str) -> bool {
    let Some((stem, ext)) = doc.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !ext.is_empty()
        && ext.len() <= 10
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && !WEB_TLDS.contains(&ext.to_ascii_lowercase().as_str())
}

fn is_relatum_slug_doc(doc: &str, has_relatum_prefix: bool) -> bool {
    if has_relatum_prefix {
        return !doc.is_empty();
    }
    if is_path_doc(doc) {
        return true;
    }
    if let Some((stem, ext)) = doc.rsplit_once('.') {
        return !stem.is_empty() && DOC_EXTS.contains(&ext.to_ascii_lowercase().as_str());
    }
    let low = doc.to_ascii_lowercase();
    if KNOWN_RELATUM_PREFIXES.contains(&low.as_str()) {
        return true;
    }
    if let Some((lhs, rhs)) = low.split_once('-') {
        return KNOWN_RELATUM_ID_PREFIXES.contains(&lhs)
            && !rhs.is_empty()
            && rhs.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// Returns `true` when `text` contains at least one `<file-or-path>#L<start>(-L<end>)`
/// 1-based line span citation or a Relatum/constitution `<id-or-doc>#<section-slug>`
/// citation. Rejects URL `#fragment`s (`https://example.com#top`), bare `#L0`/`#L12`,
/// bare non-file/non-id anchors (`done#ok`, `foo#bar`), and trivial tokens (`PR#42`).
pub fn has_leaf_citation(text: &str) -> bool {
    const NON_DOC_PREFIXES: &[&str] = &[
        "pr", "gh", "mr", "cr", "c", "f", "issue", "issues", "bug", "ticket", "item", "step",
        "part", "case", "line", "commit",
    ];
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b != b'#' {
            continue;
        }
        // Ignore Markdown headings (`# Heading` / `## Heading`) and bare `#...`.
        if i == 0 || bytes[i - 1] == b'#' || !is_doc_char(bytes[i - 1]) {
            continue;
        }
        let mut doc_start = i;
        while doc_start > 0 && is_doc_char(bytes[doc_start - 1]) {
            doc_start -= 1;
        }
        let doc = &text[doc_start..i];
        let (is_url, has_relatum_prefix) = is_url_context(text, doc_start, i, doc);
        if is_url {
            continue;
        }
        let mut frag_end = i + 1;
        while frag_end < bytes.len() && is_frag_char(bytes[frag_end]) {
            frag_end += 1;
        }
        let frag = &text[i + 1..frag_end];
        if frag.is_empty() {
            continue;
        }
        let doc_low = doc.to_ascii_lowercase();
        if !has_relatum_prefix && NON_DOC_PREFIXES.contains(&doc_low.as_str()) {
            continue;
        }
        // 1. `<file-or-path>#L<start>(-L<end>)` with 1-based line numbers (`start >= 1`, `end >= start`).
        //    Any `#L<digit>...` fragment is strictly a line-span attempt (never a section slug).
        if frag
            .strip_prefix('L')
            .is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            if is_valid_line_span_fragment(frag)
                && (has_relatum_prefix || is_path_doc(doc) || is_file_with_ext(doc))
            {
                return true;
            }
            continue;
        }
        // 2. `<relatum-id-or-doc>#<section-slug>`: requires valid doc/Relatum prefix and alphabetic section slug (>= 2 chars).
        let frag_ok = frag.len() >= 2
            && frag.as_bytes()[0].is_ascii_alphabetic()
            && frag.bytes().any(|c| c.is_ascii_alphabetic());
        if frag_ok && is_relatum_slug_doc(doc, has_relatum_prefix) {
            return true;
        }
    }
    false
}

/// Check `SubagentStop` hand-back text against the Coupling-Zone Epistemic Gate.
///
/// Returns `None` on `R0` Green Zone, on retry (`stop_hook_active: true`), when
/// `agent_type` is empty, or when valid leaf citations are present. Returns
/// `Some(reason)` blocking once on `R1`/`R2` when citations are missing (including
/// empty or whitespace-only hand-backs).
pub fn check_subagent_citations(
    project: &Path,
    harness: Option<&Path>,
    v: &Value,
    report_text: Option<&str>,
) -> Option<String> {
    if v.get("stop_hook_active").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let kind = v
        .get("agent_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if kind.is_empty() {
        return None;
    }
    let tier = active_risk_tier(project, harness, v);
    if tier == "R0" {
        return None;
    }
    let text = report_text
        .or_else(|| v.get("last_assistant_message").and_then(Value::as_str))
        .unwrap_or("");
    if has_leaf_citation(text) {
        return None;
    }
    Some(format!(
        "Mem-Harness (Coupling-Zone Epistemic Gate, {tier}): Yellow/Red Zone work must cite consulted rule/constitution leaf spans (`<doc>#L<start>-L<end>` or `<id>#<section>`) in the hand-back before stopping."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r0_skips_citations_and_r1_r2_verify_leaf_spans() {
        let dir = std::env::temp_dir();
        assert!(has_leaf_citation("Followed docs/invariants.md#L12-L44"));
        assert!(has_leaf_citation(
            "Applied _shared/core-engineering-laws#chestertons-fence"
        ));
        assert!(!has_leaf_citation("## Summary\nUpdated parser.\n"));

        let r0 = mh_json::parse(
            r#"{"agent_type":"builder","risk_tier":"R0","last_assistant_message":"Done."}"#,
        )
        .unwrap();
        assert!(check_subagent_citations(&dir, None, &r0, None).is_none());

        let r2_missing = mh_json::parse(
            r#"{"agent_type":"builder","risk_tier":"R2","last_assistant_message":"Updated auth parser."}"#,
        )
        .unwrap();
        assert!(check_subagent_citations(&dir, None, &r2_missing, None).is_some());

        let r2_ok = mh_json::parse(
            r#"{"agent_type":"builder","risk_tier":"R2","last_assistant_message":"Updated auth parser per specs/auth.md#L10-L28."}"#,
        )
        .unwrap();
        assert!(check_subagent_citations(&dir, None, &r2_ok, None).is_none());
    }
}
