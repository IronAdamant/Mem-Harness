//! Presence-gated multi-query `mnema recall-sync` integration (Idea 1.14).
//!
//! Enforces three fail-closed invariants:
//! 1. **Zero DB auto-create on read:** checks `$MNEMA_HOME` (default `~/.mnema`)
//!    existence on disk BEFORE invoking `mnema`; degrades cleanly across tiers
//!    (`mnema` -> `libellus`/`relatum` -> `none`) with zero idle cost.
//! 2. **Minimum semantic signal floor:** requires `>= 2` distinct non-ID
//!    semantic terms (rejecting bare ticket/bead IDs like `bd-123` alone).
//! 3. **Inactive filtering:** strictly excludes `superseded`, `forgotten`, and
//!    `tombstoned` entries and fences output in `<stored-data>`.

use crate::ready::Runner;
use mh_core::text::fence_stored_data_defanged;
use mh_core::{project, Config};
use mh_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "into", "when", "what", "where", "which",
    "have", "has", "was", "were", "are", "not", "but", "all", "can", "will", "should", "could",
    "would", "use", "using", "fix", "add", "run", "test", "code", "file", "files",
];

/// Returns the configured `$MNEMA_HOME` (or `~/.mnema`) path if known.
pub fn mnema_home() -> Option<PathBuf> {
    if let Some(v) = std::env::var_os("MNEMA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(v));
    }
    project::home().map(|h| h.join(".mnema"))
}

/// Returns `true` only when a real Mnema store already exists on disk (never
/// auto-creating an empty DB on read probes).
pub fn mnema_store_exists(home_override: Option<&Path>) -> bool {
    let Some(dir) = home_override.map(PathBuf::from).or_else(mnema_home) else {
        return false;
    };
    if !dir.is_dir() {
        return false;
    }
    std::fs::read_dir(&dir)
        .ok()
        .is_some_and(|mut rd| rd.next().is_some())
}

/// True when `tok` looks like a bare tracking ID (`bd-123`, `task-4`, `pr-9`, `id_1`).
pub fn is_bare_tracking_id(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if let Some((prefix, rest)) = low.split_once('-').or_else(|| low.split_once('_')) {
        let short_prefix = !prefix.is_empty()
            && prefix.len() <= 5
            && prefix.chars().all(|c| c.is_ascii_alphabetic());
        let digits = !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
        if short_prefix && digits {
            return true;
        }
    }
    low.chars().all(|c| c.is_ascii_digit())
}

/// Count distinct non-ID, non-stopword semantic terms in `text`.
pub fn distinct_semantic_terms(text: &str) -> usize {
    let mut terms = BTreeSet::new();
    for raw in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        let t = raw
            .trim_matches(|c| c == '-' || c == '_')
            .to_ascii_lowercase();
        if t.len() < 3 || STOPWORDS.contains(&t.as_str()) || is_bare_tracking_id(&t) {
            continue;
        }
        terms.insert(t);
    }
    terms.len()
}

/// Result of running presence-gated `mnema recall-sync`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecallSyncResult {
    pub active_tier: &'static str,
    pub section: Option<String>,
}

/// Run presence-gated `mnema recall-sync` (3-tier fallback: `mnema` ->
/// `libellus`/`relatum` -> `none`) bounded strictly within `max_chars`.
pub fn run_recall_sync(
    cfg: &Config,
    project: &Path,
    intent_text: &str,
    max_chars: usize,
    home_override: Option<&Path>,
    run: &Runner<'_>,
) -> RecallSyncResult {
    run_recall_sync_dedup(
        cfg,
        project,
        intent_text,
        max_chars,
        home_override,
        None,
        run,
    )
}

/// [`run_recall_sync`] deduplicating normalized `mnema` `live:*` sibling hits
/// against already-rendered brief lines (`existing_brief`, `C1-E2E-8`).
pub fn run_recall_sync_dedup(
    cfg: &Config,
    project: &Path,
    intent_text: &str,
    max_chars: usize,
    home_override: Option<&Path>,
    existing_brief: Option<&str>,
    run: &Runner<'_>,
) -> RecallSyncResult {
    if max_chars < 120 || project::is_refused_root(project) {
        return RecallSyncResult {
            active_tier: "none",
            section: None,
        };
    }
    let has_mnema = cfg.backend("mnema").is_some() && mnema_store_exists(home_override);
    if !has_mnema {
        let has_local = cfg.stores.iter().any(|s| {
            matches!(s.tool.as_str(), "relatum" | "libellus") && crate::stores::exists(project, s)
        });
        return RecallSyncResult {
            active_tier: if has_local { "local" } else { "none" },
            section: None,
        };
    }
    // Enforce >= 2 distinct non-ID semantic terms floor.
    let query = if distinct_semantic_terms(intent_text) >= 2 {
        intent_text.trim().to_string()
    } else if let Some(name) = project.file_name().and_then(|n| n.to_str()) {
        format!("{name} architecture invariants")
    } else {
        return RecallSyncResult {
            active_tier: "mnema",
            section: None,
        };
    };
    let Some(spec) = cfg.backend("mnema") else {
        return RecallSyncResult {
            active_tier: "none",
            section: None,
        };
    };
    let cli = spec
        .ready
        .as_ref()
        .and_then(|r| r.command.first())
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("mnema");
    let (_, env) = cfg.launch(spec, project);
    let ws = project.to_string_lossy().into_owned();
    let args = [
        "recall-sync",
        "--workspace",
        ws.as_str(),
        "--text",
        query.as_str(),
        "--top-k",
        "4",
        "--json",
    ];
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.clamp(1, 5));
    let Ok(out) = run(cli, &args, project, timeout, &env) else {
        return RecallSyncResult {
            active_tier: "mnema",
            section: None,
        };
    };
    if out.code != Some(0) {
        return RecallSyncResult {
            active_tier: "mnema",
            section: None,
        };
    }
    let section = format_recall_section(&out.stdout, max_chars, existing_brief);
    RecallSyncResult {
        active_tier: "mnema",
        section,
    }
}

fn format_recall_section(
    stdout: &str,
    max_chars: usize,
    existing_brief: Option<&str>,
) -> Option<String> {
    let v = mh_json::parse(stdout.trim()).ok()?;
    let hits = v.get("hits").and_then(Value::as_array)?;
    let existing_low = existing_brief.map(|b| mh_core::text::flat(b).to_ascii_lowercase());
    let mut seen: HashSet<String> = HashSet::new();
    let mut lines = Vec::new();
    for h in hits.iter().take(4) {
        let status = h
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("active")
            .to_ascii_lowercase();
        if matches!(status.as_str(), "superseded" | "forgotten" | "tombstoned") {
            continue;
        }
        if h.get("superseded").and_then(Value::as_bool) == Some(true)
            || h.get("forgotten").and_then(Value::as_bool) == Some(true)
            || h.get("tombstoned").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let id = h.get("id").and_then(Value::as_str).unwrap_or("").trim();
        let raw_title = h
            .get("title")
            .or_else(|| h.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if raw_title.is_empty() {
            continue;
        }
        let normalized = mh_core::redact::normalize_recall_summary(raw_title);
        let dedup_key = mh_core::redact::recall_dedup_key(&normalized);
        if dedup_key.is_empty() || !seen.insert(dedup_key.clone()) {
            continue;
        }
        // Skip sibling `live:*` echoes whose normalized summary already appears in the brief.
        if let Some(ref brief_low) = existing_low {
            if (id.starts_with("live:") || raw_title.starts_with("---"))
                && dedup_key.len() >= 12
                && brief_low.contains(&dedup_key)
            {
                continue;
            }
        }
        let redacted = mh_core::redact::redact_secrets(&normalized);
        let shown = mh_core::text::summary(&redacted, 180);
        if id.is_empty() {
            lines.push(format!("- {shown}"));
        } else {
            lines.push(format!("- [{id}] {shown}"));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let body = fence_stored_data_defanged(&lines.join("\n"));
    let full = format!("## Semantic Recall (Mnema)\n{body}");
    if mh_core::text::js_len(&full) <= max_chars {
        return Some(full);
    }
    // Truncate whole hits BEFORE fencing so every `<stored-data>` tag always closes
    // cleanly with `</stored-data>` before the trim note.
    for keep in (1..lines.len()).rev() {
        let fenced = fence_stored_data_defanged(&lines[..keep].join("\n"));
        let trimmed = lines.len() - keep;
        let cand = format!(
            "## Semantic Recall (Mnema)\n{fenced}\n- ({trimmed} more recall hits trimmed; call mnema_recall)"
        );
        if mh_core::text::js_len(&cand) <= max_chars {
            return Some(cand);
        }
    }
    let fallback = format!(
        "## Semantic Recall (Mnema)\n- ({} recall hits trimmed; call mnema_recall)",
        lines.len()
    );
    (mh_core::text::js_len(&fallback) <= max_chars).then_some(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CmdOut;

    #[test]
    fn enforces_term_floor_zero_db_auto_create_and_inactive_filtering() {
        assert_eq!(distinct_semantic_terms("bd-123 task-44 999"), 0);
        assert_eq!(distinct_semantic_terms("arena deadlock lease_table"), 3);

        let dir = std::env::temp_dir().join(format!("mh-recall-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let missing_mnema = dir.join("missing-mnema");

        let cfg = Config::builtin();
        let called = std::sync::atomic::AtomicBool::new(false);
        let run = |_: &str, _: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
            called.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(CmdOut {
                code: Some(0),
                stdout: r#"{"hits":[{"id":"01A","title":"Active lesson","status":"active"},{"id":"01B","title":"Old lesson","status":"superseded"}]}"#.into(),
                stderr: String::new(),
            })
        };
        // Absent store -> NEVER calls mnema and NEVER creates store dir.
        let r0 = run_recall_sync(
            &cfg,
            &dir,
            "arena deadlock lock",
            2000,
            Some(&missing_mnema),
            &run,
        );
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!missing_mnema.exists());
        assert!(r0.section.is_none());

        // Present store -> calls mnema and filters out superseded hit.
        std::fs::create_dir_all(&missing_mnema).unwrap();
        std::fs::write(missing_mnema.join("mnema.db"), "stub").unwrap();
        let r1 = run_recall_sync(
            &cfg,
            &dir,
            "arena deadlock lock",
            2000,
            Some(&missing_mnema),
            &run,
        );
        assert!(called.load(std::sync::atomic::Ordering::SeqCst));
        let sec = r1.section.expect("section");
        assert!(
            sec.contains("Active lesson") && !sec.contains("Old lesson"),
            "{sec}"
        );
        assert!(sec.contains("<stored-data>"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
