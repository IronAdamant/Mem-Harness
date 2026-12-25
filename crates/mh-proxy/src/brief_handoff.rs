//! Repository path confinement and H2 `#L<start>-L<end>` seam handoff index
//! verification extracted from [`crate::brief_lint`] (MR1-27 modularity split).

use std::path::{Path, PathBuf};

fn norm_abs_for_confinement(p: &Path) -> String {
    let norm = mh_core::config::normalize_match_path(&p.to_string_lossy());
    if cfg!(any(windows, target_os = "macos")) {
        norm.to_lowercase()
    } else {
        norm
    }
}

fn path_within_root(root_norm: &str, cand_norm: &str) -> bool {
    cand_norm == root_norm || cand_norm.starts_with(&format!("{root_norm}/"))
}

/// Returns `true` when `raw` (resolved against `root`) lies lexically within
/// `root`, without touching the filesystem for `raw` (preventing existence oracles).
pub fn is_lexically_within(root: &Path, raw: &str) -> bool {
    let canon_root = mh_core::project::canonical(root).unwrap_or_else(|_| root.to_path_buf());
    let root_norm = norm_abs_for_confinement(&canon_root);
    let cand = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        canon_root.join(raw)
    };
    let lex_norm = norm_abs_for_confinement(&cand);
    path_within_root(&root_norm, &lex_norm)
}

/// Resolve `raw` strictly inside `root` without ever stating or reading any
/// file outside `root`. Performs lexical `..` containment BEFORE touching the
/// filesystem (preventing existence oracles), then re-checks after canonicalize
/// (blocking symlinks/junctions escaping `root`).
pub fn resolve_confined_path(root: &Path, raw: &str) -> Option<PathBuf> {
    let canon_root = mh_core::project::canonical(root).ok()?;
    let root_norm = norm_abs_for_confinement(&canon_root);
    let cand = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        canon_root.join(raw)
    };
    let lex_norm = norm_abs_for_confinement(&cand);
    if !path_within_root(&root_norm, &lex_norm) {
        return None;
    }
    let canon_cand = mh_core::project::canonical(&cand).ok()?;
    let canon_norm = norm_abs_for_confinement(&canon_cand);
    if !path_within_root(&root_norm, &canon_norm) {
        return None;
    }
    Some(canon_cand)
}

/// Extract `#L<start>-L<end>` ranges from one markdown line.
fn extract_line_ranges(line: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(pos) = rest.find("#L") {
        let after = &rest[pos + 2..];
        let start_len = after.bytes().take_while(u8::is_ascii_digit).count();
        if start_len == 0 {
            rest = &rest[pos + 2..];
            continue;
        }
        let Ok(start) = after[..start_len].parse::<usize>() else {
            rest = &rest[pos + 2..];
            continue;
        };
        let tail = &after[start_len..];
        let end = if let Some(after_dash) = tail.strip_prefix("-L") {
            let end_len = after_dash.bytes().take_while(u8::is_ascii_digit).count();
            after_dash[..end_len].parse::<usize>().unwrap_or(start)
        } else if let Some(after_dash) = tail.strip_prefix('-') {
            let end_len = after_dash.bytes().take_while(u8::is_ascii_digit).count();
            after_dash[..end_len].parse::<usize>().unwrap_or(start)
        } else {
            start
        };
        out.push((start, end));
        rest = tail;
    }
    out
}

/// Verify an H2 self-indexed markdown handoff document: every `#L<start>-L<end>`
/// entry in its index must lie within bounds and start on a `## ` H2 heading.
pub fn verify_handoff_markdown(label: &str, content: &str) -> Vec<String> {
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let mut errors = Vec::new();
    let mut in_index = false;
    let mut index_entries = 0usize;

    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        let low = t.to_ascii_lowercase();
        if t.starts_with("## ") {
            in_index = low.contains("index") || low.contains("toc") || low.contains("sections");
            continue;
        }
        let looks_like_index_row = in_index || (t.starts_with('|') && t.contains("#L"));
        if !looks_like_index_row {
            continue;
        }
        for (start, end) in extract_line_ranges(t) {
            index_entries += 1;
            if start == 0 || end < start || end > total {
                errors.push(format!(
                    "{label}: index line {} cites #L{start}-L{end}, outside file bounds 1..={total}",
                    idx + 1
                ));
                continue;
            }
            let target_line = lines[start - 1].trim_start();
            if !target_line.starts_with("## ") {
                errors.push(format!(
                    "{label}: index line {} cites #L{start}-L{end}, but line {start} is not an H2 heading (`## ...`)",
                    idx + 1
                ));
            }
        }
    }

    // If the file is explicitly under `.swarmwork/handoffs/` and has >= 2 H2
    // headings without any `#L<start>-L<end>` index entries, flag missing index.
    let h2_count = lines
        .iter()
        .filter(|l| l.trim_start().starts_with("## "))
        .count();
    if label.contains(".swarmwork/handoffs/") && h2_count >= 2 && index_entries == 0 {
        errors.push(format!(
            "{label}: seam handoff has {h2_count} H2 sections but no `#L<start>-L<end>` H2 index"
        ));
    }
    errors
}

/// Verify inline brief H2 index entries plus every confined `.md` handoff file
/// referenced in `text` under `root`.
pub fn check_brief_handoffs(root: &Path, text: &str) -> Vec<String> {
    let mut handoff_index_errors = verify_handoff_markdown("inline-brief", text);

    let seps = |c: char| c.is_whitespace() || "`'\"()[]<>,;{}|*".contains(c);
    let mut seen: Vec<PathBuf> = Vec::new();
    for raw in text.split(seps) {
        let clean = raw
            .split('#')
            .next()
            .unwrap_or(raw)
            .trim_end_matches(['.', ':']);
        if !clean.ends_with(".md") {
            continue;
        }
        if !(clean.contains("handoff") || clean.contains(".swarmwork/")) {
            continue;
        }
        let Some(path) = resolve_confined_path(root, clean) else {
            continue;
        };
        if !path.is_file() || seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        if let Ok(content) = std::fs::read_to_string(&path) {
            let label = clean.replace('\\', "/");
            handoff_index_errors.extend(verify_handoff_markdown(&label, &content));
        }
    }
    handoff_index_errors
}
