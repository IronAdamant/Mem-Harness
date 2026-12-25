//! Recall hit YAML-frontmatter normalization and canonical deduplication keys
//! extracted from [`super::redact`] for modularity (`<500` exec LOC).

/// Normalize a recall hit summary/title, unwrapping flattened or multiline YAML
/// frontmatter emitted by `mnema` `live:*` sibling reads (`"--- kind: decision
/// summary: Keep zero deps status: active --- Body"`) so sibling hits render
/// cleanly and deduplicate against `relatum`/`libellus` (`C1-E2E-8`).
pub fn normalize_recall_summary(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with("---") {
        return trimmed.to_string();
    }
    if let Some(rest) = trimmed
        .strip_prefix("---\r\n")
        .or_else(|| trimmed.strip_prefix("---\n"))
    {
        if let Some((fm, body)) = rest.split_once("\n---") {
            for line in fm.lines() {
                let l = line.trim();
                if let Some(val) = l
                    .strip_prefix("summary:")
                    .or_else(|| l.strip_prefix("title:"))
                {
                    let clean = val.trim().trim_matches(|c| c == '"' || c == '\'').trim();
                    if !clean.is_empty() {
                        return clean.to_string();
                    }
                }
            }
            let body = body.trim_start_matches(['\r', '\n']).trim();
            if !body.is_empty() {
                return body.to_string();
            }
        }
    }
    let flat = crate::text::flat(trimmed);
    let after_open = flat.trim_start_matches("---").trim();
    let (fm, body) = match after_open.split_once(" ---") {
        Some((f, b)) => (f, b.trim()),
        None => (after_open, ""),
    };
    let low = fm.to_ascii_lowercase();
    for needle in ["summary:", "title:"] {
        if let Some(idx) = low.find(needle) {
            let val_start = idx + needle.len();
            let rest = fm[val_start..].trim_start();
            let rest_low = rest.to_ascii_lowercase();
            let stop_keys = [
                " id:",
                " kind:",
                " status:",
                " author:",
                " agent:",
                " created:",
                " updated:",
                " tags:",
                " scope:",
                " superseded:",
                " superseded_by:",
                " lane:",
                " body:",
                " ---",
            ];
            let end = stop_keys
                .iter()
                .filter_map(|k| rest_low.find(k))
                .min()
                .unwrap_or(rest.len());
            let clean = rest[..end]
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .trim();
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
    }
    if !body.is_empty() {
        return body.to_string();
    }
    trimmed.to_string()
}

/// Canonical deduplication key for recall entries (case-insensitive, collapsed
/// whitespace, normalized YAML frontmatter).
pub fn recall_dedup_key(raw: &str) -> String {
    let norm = normalize_recall_summary(raw);
    crate::text::flat(&norm)
        .trim_end_matches(['.', ';', ':'])
        .to_ascii_lowercase()
}
