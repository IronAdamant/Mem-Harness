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

/// Returns true only when a settings JSON file defines `hooks` entries that
/// invoke `mem-harness`. A project `.claude/settings.local.json` that only
/// allow-lists `mcp__mem-harness__*` under `permissions.allow` is NOT a
/// shadow copy of hooks (code review finding 12).
fn settings_json_shadows_hooks(rel: &str, text: &str) -> bool {
    if !mentions_mem_harness(text) {
        return false;
    }
    if rel.ends_with("hooks.json") {
        return true;
    }
    if let Ok(v) = mh_json::parse(text.trim()) {
        if v.as_object().is_some() {
            return v
                .get("hooks")
                .is_some_and(|h| mentions_mem_harness(&h.to_json()));
        }
    }
    // Malformed settings JSON: only flag if it looks like a hook command, not an MCP allow-list.
    let low = text.to_ascii_lowercase();
    low.contains("mem-harness hook") || low.contains("mem_harness hook")
}

/// Scan `project` for stale workspace-local hook/rule/plugin shadow copies
/// that duplicate or override the active global `mem-harness` installation.
pub fn find_shadow_copies(project: &Path) -> Vec<ShadowCopy> {
    let mut found = Vec::new();

    // 1. Workspace-local hook settings files referencing mem-harness hooks.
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
            if settings_json_shadows_hooks(rel, &text) {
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
            } else if mh_core::contract::is_unsupported_env_error(e) {
                ToolStatus::UnsupportedEnv
            } else {
                ToolStatus::Fail
            };
            (st, format!("MCP tools/list failed: {e}"))
        } else {
            let tool_count = list_res.and_then(|r| r.as_ref().ok()).map_or(0, Vec::len);
            match ready {
                Some(r) => match r.effective_health() {
                    mh_core::HealthState::Ready => (
                        ToolStatus::Pass,
                        format!(
                            "READY ({}, {tool_count} tools): {}",
                            r.version.as_deref().unwrap_or("up"),
                            r.summary
                        ),
                    ),
                    mh_core::HealthState::ReadyEmpty => (
                        ToolStatus::NotRun,
                        format!("READY_EMPTY ({tool_count} tools): {}", r.summary),
                    ),
                    mh_core::HealthState::Indexing => (
                        ToolStatus::NotRun,
                        format!("INDEXING ({tool_count} tools): {}", r.summary),
                    ),
                    mh_core::HealthState::Unindexed => (
                        ToolStatus::NotRun,
                        format!("UNINDEXED ({tool_count} tools): {}", r.summary),
                    ),
                    mh_core::HealthState::Error => {
                        // C1-CB-3: corrupt stores/ledgers (e.g. legatus `Ledger error: ... local-model=UNSUPPORTED_ENV`)
                        // MUST map to FAIL, never UNSUPPORTED_ENV.
                        let st = if mh_core::contract::is_unsupported_env_error(&r.summary) {
                            ToolStatus::UnsupportedEnv
                        } else {
                            ToolStatus::Fail
                        };
                        (st, format!("ERROR ({}): {}", r.state, r.summary))
                    }
                },
                None => (
                    ToolStatus::NotRun,
                    format!("{tool_count} tools listed; readiness unknown"),
                ),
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
    // C2-CB-2: surface `.sigillum/spec-lock.manifest` health in doctor's
    // tool_ledger (`FAIL` when damaged so `doctor --json` returns `ok: false, rc=1`).
    let sl = mh_hooks::protect::spec_lock_summary(root);
    if sl.configured {
        let entry = if sl.damaged {
            ToolLedgerEntry::new(
                "spec_lock",
                ToolStatus::Fail,
                &format!(
                    "Spec-Lock ERROR (damaged): {}",
                    sl.error
                        .as_deref()
                        .unwrap_or("corrupt `.sigillum/spec-lock.manifest`")
                ),
            )
        } else {
            ToolLedgerEntry::new(
                "spec_lock",
                ToolStatus::Pass,
                &format!(
                    "{} locked path(s) in `.sigillum/spec-lock.manifest`",
                    sl.locked_count
                ),
            )
        };
        entries.push(entry);
    }
    entries
}

/// Detect installed built-in backends that are silently omitted because an
/// external user config (`~/.mem-harness/harness.json` or `$MEM_HARNESS_CONFIG`)
/// shadows `Config::builtin()` (`C1-E2E-11`).
pub fn find_omitted_builtin_backends(cfg: &Config, root: &Path) -> Vec<String> {
    if cfg.source == "built-in" {
        return Vec::new();
    }
    let builtin = Config::builtin();
    let mut omitted = Vec::new();
    for b in &builtin.backends {
        if cfg.backend(&b.name).is_none() && project::find_command(&b.command, root).is_some() {
            omitted.push(format!("{} ({})", b.name, b.command));
        }
    }
    omitted.sort();
    omitted
}

/// Check `~/.claude/settings.json` (read-only) for a `mem-harness` `PreToolUse`
/// entry whose matcher is missing any of `Agent`, `Task`, or `SendMessage`
/// (code review finding 6). Returns a warning with the exact matcher snippet to
/// ask the owner to paste; never edits any settings file.
pub fn check_claude_pre_tool_matcher(home: Option<&Path>) -> Option<String> {
    let settings = home?.join(".claude").join("settings.json");
    let text = std::fs::read_to_string(&settings).ok()?;
    let v = mh_json::parse(text.trim()).ok()?;
    let pre = v.get("hooks")?.get("PreToolUse")?.as_array()?;
    let mut saw_mh = false;
    let mut missing: Vec<&str> = Vec::new();
    for entry in pre {
        if !mentions_mem_harness(&entry.to_json()) {
            continue;
        }
        saw_mh = true;
        let matcher = entry.get("matcher").and_then(Value::as_str).unwrap_or("");
        let parts: Vec<&str> = matcher.split('|').map(str::trim).collect();
        for need in ["Agent", "Task", "SendMessage"] {
            if !parts.contains(&need) && !missing.contains(&need) {
                missing.push(need);
            }
        }
    }
    if !saw_mh || missing.is_empty() {
        return None;
    }
    Some(format!(
        "warn hooks     {} PreToolUse matcher for mem-harness is missing {}; reviewer dispatch gate will not fire until updated to: \"matcher\": \"{}\"",
        settings.display(),
        missing.join(", "),
        mh_hooks::hub::GATE_MATCHER
    ))
}

/// Check `~/.gemini/config/plugins/mem-harness/hooks.json` (read-only) for an
/// AGY `PreToolUse` entry whose matcher is missing core edit/shell/dispatch/MCP
/// gate tools (parity with [`check_claude_pre_tool_matcher`]).
pub fn check_agy_pre_tool_matcher(home: Option<&Path>) -> Option<String> {
    let hooks_path = home?
        .join(".gemini")
        .join("config")
        .join("plugins")
        .join("mem-harness")
        .join("hooks.json");
    let text = std::fs::read_to_string(&hooks_path).ok()?;
    let v = mh_json::parse(text.trim()).ok()?;
    let pre = v
        .get("mem-harness")
        .and_then(|h| h.get("PreToolUse"))
        .or_else(|| v.get("hooks").and_then(|h| h.get("PreToolUse")))
        .or_else(|| v.get("PreToolUse"))
        .and_then(Value::as_array)?;
    let mut saw_mh = false;
    let mut all_matchers = String::new();
    for entry in pre {
        if !mentions_mem_harness(&entry.to_json()) {
            continue;
        }
        saw_mh = true;
        if let Some(m) = entry.get("matcher").and_then(Value::as_str) {
            if !all_matchers.is_empty() {
                all_matchers.push('|');
            }
            all_matchers.push_str(m);
        }
    }
    if !saw_mh {
        return None;
    }
    let parts: Vec<&str> = all_matchers.split('|').map(str::trim).collect();
    let mut missing: Vec<&str> = Vec::new();
    for need in [
        "write_file",
        "edit_file",
        "run_command",
        "run_workflow",
        "manage_task",
        "invoke_subagent",
        "call_mcp_tool",
        ".*harness_verify_diff",
    ] {
        if !parts.contains(&need) && !missing.contains(&need) {
            missing.push(need);
        }
    }
    if missing.is_empty() {
        return None;
    }
    Some(format!(
        "warn hooks     {} PreToolUse matcher for mem-harness is missing {}; reinstall the AGY plugin with `mem-harness install --host agy`",
        hooks_path.display(),
        missing.join(", ")
    ))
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

    #[test]
    fn settings_local_allow_list_only_is_not_a_shadow_copy_and_matcher_warning_fires() {
        let dir = tmp("finding12-6");
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        // Finding 12: allow-listing mcp__mem-harness__* in settings.local.json is NOT a shadow copy.
        std::fs::write(
            dir.join(".claude/settings.local.json"),
            r#"{"permissions":{"allow":["mcp__mem-harness__*"]}}"#,
        )
        .unwrap();
        assert!(find_shadow_copies(&dir).is_empty());

        // Finding 6: PreToolUse matcher missing Agent|Task|SendMessage is flagged with exact snippet.
        std::fs::write(
            dir.join(".claude/settings.json"),
            r#"{"hooks":{"PreToolUse":[{"matcher":"Write|Edit|MultiEdit|NotebookEdit","hooks":[{"type":"command","command":"mem-harness hook pre-tool"}]}]}}"#,
        )
        .unwrap();
        let warn =
            check_claude_pre_tool_matcher(Some(&dir)).expect("must warn on missing dispatch tools");
        assert!(
            warn.contains("Agent, Task, SendMessage") && warn.contains(mh_hooks::hub::GATE_MATCHER),
            "{warn}"
        );

        // Updated matcher produces no warning.
        std::fs::write(
            dir.join(".claude/settings.json"),
            format!(
                r#"{{"hooks":{{"PreToolUse":[{{"matcher":"{}","hooks":[{{"type":"command","command":"mem-harness hook pre-tool"}}]}}]}}}}"#,
                mh_hooks::hub::GATE_MATCHER
            ),
        )
        .unwrap();
        assert!(check_claude_pre_tool_matcher(Some(&dir)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn c1_cb3_corrupt_legatus_ledger_maps_to_fail_even_when_mcp_lists_tools() {
        let dir = tmp("cb3-ledger");
        let exe_path = std::env::current_exe().unwrap();
        let mut cfg = Config::builtin();
        cfg.backends.retain(|b| b.name == "legatus");
        cfg.backends[0].command = exe_path.to_string_lossy().into_owned();
        let readiness = vec![Readiness {
            backend: "legatus".into(),
            cli: "legatus".into(),
            ready: Some(false),
            state: "unknown".into(),
            summary: "Ledger error: corrupt jsonl line 2; local-model=UNSUPPORTED_ENV".into(),
            fix: Some("fix ledger".into()),
            version: Some("0.2.7".into()),
            behind_commits: None,
            analysed_at: None,
            reviewer_tools: Vec::new(),
            groups_off: Vec::new(),
            health: Some(mh_core::HealthState::Error),
        }];
        let lists = vec![("legatus".to_string(), Ok(vec![]))];
        let ledger = build_doctor_ledger(&cfg, &dir, &readiness, &lists, &[]);
        let leg = ledger.iter().find(|e| e.tool == "legatus").unwrap();
        assert_eq!(
            leg.status,
            ToolStatus::Fail,
            "corrupt legatus ledger with local-model=UNSUPPORTED_ENV must map to FAIL: {leg:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_pre_tool_matcher_audits_real_plugin_schema() {
        let dir = tmp("agy-matcher");
        let plugin_dir = dir.join(".gemini/config/plugins/mem-harness");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        // Real plugin hooks.json emitted by `mem-harness install --host agy` passes cleanly.
        let full_hooks = crate::agy_install::agy_hooks_json("/usr/local/bin/mem-harness");
        std::fs::write(plugin_dir.join("hooks.json"), full_hooks.to_json()).unwrap();
        assert!(check_agy_pre_tool_matcher(Some(&dir)).is_none());

        // Narrowed matcher under `"mem-harness": {"PreToolUse": [...]}` must warn.
        std::fs::write(
            plugin_dir.join("hooks.json"),
            r#"{"mem-harness":{"PreToolUse":[{"matcher":"write_file","hooks":[{"type":"command","command":"mem-harness hook --host agy pre-tool"}]}]}}"#,
        )
        .unwrap();
        let warn = check_agy_pre_tool_matcher(Some(&dir))
            .expect("must warn on narrowed AGY plugin matcher");
        for missing in [
            "edit_file",
            "run_command",
            "run_workflow",
            "manage_task",
            "invoke_subagent",
            "call_mcp_tool",
            ".*harness_verify_diff",
        ] {
            assert!(warn.contains(missing), "missing {missing} in: {warn}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
