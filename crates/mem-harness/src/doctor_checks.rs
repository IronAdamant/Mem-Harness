//! Extra `mem-harness doctor` checks for Section 2.1.4 & Cross-Cutting #3:
//!
//! - **Shadow-copy ban (`#9`)**: detects stale workspace-local hook/rule files
//!   under `.claude/`, `.gemini/`, `.agent/`, `.agy/` that duplicate or override
//!   the active global `mem-harness` bundle.
//! - **Contract 1 5-state `tool_ledger`**: emits uniform
//!   `PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN` entries for
//!   `mem-harness doctor --json`.

use mh_core::contract::{ToolLedgerEntry, ToolStatus};
use mh_core::{project, Config};
use mh_hooks::ready::Readiness;
use mh_json::Value;
use std::path::Path;

/// One detected workspace-local shadow copy of hooks, rules, or plugin files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShadowCopy {
    pub path: String,
    pub reason: String,
}

impl ShadowCopy {
    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            ("path", Value::str(self.path.clone())),
            ("reason", Value::str(self.reason.clone())),
        ])
    }
}

fn mentions_mem_harness(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("mem-harness") || low.contains("mem_harness")
}

/// Scan `project` for stale workspace-local hook/rule/plugin shadow copies
/// that duplicate or override the active global `mem-harness` installation.
pub fn find_shadow_copies(project: &Path) -> Vec<ShadowCopy> {
    let mut found = Vec::new();

    // 1. Workspace-local hook settings files referencing mem-harness.
    const HOOK_CONFIGS: &[&str] = &[
        ".claude/settings.json",
        ".claude/settings.local.json",
        ".gemini/hooks.json",
        ".gemini/settings.json",
        ".agent/hooks.json",
        ".agy/hooks.json",
    ];
    for rel in HOOK_CONFIGS {
        let p = project.join(rel);
        if let Ok(text) = std::fs::read_to_string(&p) {
            if mentions_mem_harness(&text) {
                found.push(ShadowCopy {
                    path: (*rel).to_string(),
                    reason: "workspace-local hook config shadows the global mem-harness bundle; remove duplicate mem-harness hook entries here".into(),
                });
            }
        }
    }

    // 2. Workspace-local rule shadow copies duplicating mem-harness rules.
    const RULE_FILES: &[&str] = &[
        ".gemini/rules/AGENTS.md",
        ".agent/rules/AGENTS.md",
        ".agy/rules/AGENTS.md",
        ".claude/rules/mem-harness.md",
    ];
    for rel in RULE_FILES {
        let p = project.join(rel);
        if let Ok(text) = std::fs::read_to_string(&p) {
            if mentions_mem_harness(&text) {
                found.push(ShadowCopy {
                    path: (*rel).to_string(),
                    reason: "workspace-local rules file shadows the installed mem-harness rules bundle; keep only the installed plugin copy".into(),
                });
            }
        }
    }

    // 3. Workspace-local hook script directories or plugin directories containing mem-harness copies.
    const HOOK_DIRS: &[&str] = &[
        ".claude/hooks",
        ".gemini/hooks",
        ".agent/hooks",
        ".agy/hooks",
    ];
    for dir_rel in HOOK_DIRS {
        let dir = project.join(dir_rel);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_file() {
                    continue;
                }
                let fname = e.file_name().to_string_lossy().into_owned();
                let body = std::fs::read_to_string(&p).unwrap_or_default();
                if mentions_mem_harness(&fname) || mentions_mem_harness(&body) {
                    found.push(ShadowCopy {
                        path: format!("{dir_rel}/{fname}"),
                        reason:
                            "workspace-local hook script shadows the native mem-harness hook binary"
                                .into(),
                    });
                }
            }
        }
    }

    const PLUGIN_DIRS: &[&str] = &[
        ".claude/plugins/mem-harness",
        ".gemini/plugins/mem-harness",
        ".agent/plugins/mem-harness",
        ".agy/plugins/mem-harness",
    ];
    for dir_rel in PLUGIN_DIRS {
        if project.join(dir_rel).exists() {
            found.push(ShadowCopy {
                path: (*dir_rel).to_string(),
                reason: "workspace-local plugin copy shadows the global mem-harness plugin bundle"
                    .into(),
            });
        }
    }

    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Build the uniform Contract 1 5-state `tool_ledger` for `mem-harness doctor --json`.
pub fn build_doctor_ledger(
    cfg: &Config,
    root: &Path,
    readiness: &[Readiness],
    lists: &[(String, Result<Vec<Value>, String>)],
    shadows: &[ShadowCopy],
) -> Vec<ToolLedgerEntry> {
    let mut entries = Vec::new();
    for b in &cfg.backends {
        let bin_found = project::find_command(&b.command, root).is_some();
        let list_res = lists.iter().find(|(n, _)| n == &b.name).map(|(_, r)| r);
        let ready = readiness.iter().find(|r| r.backend == b.name);
        let (status, evidence) = if !bin_found {
            (
                ToolStatus::NotInstalled,
                format!("`{}` not found on PATH or ~/.cargo/bin", b.command),
            )
        } else if let Some(Err(e)) = list_res {
            let low = e.to_ascii_lowercase();
            let st = if low.contains("not found") || low.contains("no such file") {
                ToolStatus::NotInstalled
            } else if low.contains("unsupported") || low.contains("not a git") {
                ToolStatus::UnsupportedEnv
            } else {
                ToolStatus::Fail
            };
            (st, format!("MCP tools/list failed: {e}"))
        } else {
            let tool_count = list_res.and_then(|r| r.as_ref().ok()).map_or(0, Vec::len);
            match ready {
                Some(r) if r.ready == Some(true) => (
                    ToolStatus::Pass,
                    format!(
                        "{} ({tool_count} tools): {}",
                        r.version.as_deref().unwrap_or("up"),
                        r.summary
                    ),
                ),
                Some(r) if r.ready == Some(false) => {
                    let st = if matches!(r.state.as_str(), "missing" | "empty") {
                        ToolStatus::NotRun
                    } else if r.summary.to_ascii_lowercase().contains("not a git")
                        || r.summary.to_ascii_lowercase().contains("unsupported")
                    {
                        ToolStatus::UnsupportedEnv
                    } else {
                        ToolStatus::Fail
                    };
                    (st, format!("{}: {}", r.state, r.summary))
                }
                Some(r) => (
                    ToolStatus::Pass,
                    format!("{tool_count} tools; {}", r.summary),
                ),
                None => (ToolStatus::Pass, format!("{tool_count} tools listed")),
            }
        };
        entries.push(ToolLedgerEntry::new(&b.name, status, &evidence));
    }

    let shadow_entry = if shadows.is_empty() {
        ToolLedgerEntry::new(
            "shadow-copy-check",
            ToolStatus::Pass,
            "0 workspace-local hook/rule shadow copies",
        )
    } else {
        let paths: Vec<&str> = shadows.iter().map(|s| s.path.as_str()).collect();
        ToolLedgerEntry::new(
            "shadow-copy-check",
            ToolStatus::Fail,
            &format!("{} shadow copy(ies): {}", shadows.len(), paths.join(", ")),
        )
    };
    entries.push(shadow_entry);
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let d =
            std::env::temp_dir().join(format!("mh-shadow-{}-{tag}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn clean_repo_has_zero_shadow_copies_and_planted_ones_are_flagged() {
        let dir = tmp("detect");
        assert!(find_shadow_copies(&dir).is_empty());

        // Unrelated workspace settings do not trigger false positives.
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::write(dir.join(".claude/settings.json"), r#"{"theme":"dark"}"#).unwrap();
        assert!(find_shadow_copies(&dir).is_empty());

        // Plant shadow copies in .gemini/hooks.json, .claude/rules/mem-harness.md, and .gemini/hooks/run.sh.
        std::fs::create_dir_all(dir.join(".gemini/hooks")).unwrap();
        std::fs::write(
            dir.join(".gemini/hooks.json"),
            r#"{"mem-harness":{"SessionStart":[{"type":"command","command":"mem-harness hook --host agy session-start"}]}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(dir.join(".claude/rules")).unwrap();
        std::fs::write(
            dir.join(".claude/rules/mem-harness.md"),
            "# Mem-Harness rules copy\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".gemini/hooks/mem-harness-pre.sh"),
            "#!/bin/sh\nmem-harness hook pre-tool\n",
        )
        .unwrap();

        let hits = find_shadow_copies(&dir);
        let paths: Vec<&str> = hits.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                ".claude/rules/mem-harness.md",
                ".gemini/hooks.json",
                ".gemini/hooks/mem-harness-pre.sh",
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
