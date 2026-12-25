//! Subagent identity parsing, per-agent PostToolUse write tracking,
//! protected-scope checking, and git dirty-disk verification (`MH2-5`).

use super::Deps;
use mh_core::{identity::subagent_name, Config};
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) fn subagent_from(stdin: &str) -> Result<String, String> {
    let v = mh_json::parse(stdin.trim())
        .map_err(|e| format!("subagent-start stdin is not JSON ({})", e.msg))?;
    if v.as_object().is_none() {
        return Err(
            "subagent-start stdin must be a JSON object with agent_type and/or agent_id"
                .to_string(),
        );
    }
    let field = |k: &str| match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => match x.as_str() {
            Some(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            None => Err(format!("{k} must be a string")),
        },
    };
    let (kind, id) = (field("agent_type")?, field("agent_id")?);
    if kind.is_none() && id.is_none() {
        return Err("subagent-start stdin needs agent_type and/or agent_id".to_string());
    }
    Ok(subagent_name(
        kind.as_deref().unwrap_or(""),
        id.as_deref().unwrap_or(""),
    ))
}

/// Record one file written by a subagent's own PostToolUse edit tool call.
pub(super) fn record_agent_write(
    cfg: &Config,
    project: &Path,
    state: &Path,
    session: &str,
    agent: &str,
    v: &Value,
) {
    if session.is_empty() || agent.is_empty() {
        return;
    }
    let tool = v.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let is_edit = crate::hub::GATE_TOOLS
        .iter()
        .any(|t| t.eq_ignore_ascii_case(tool))
        || cfg
            .brief
            .edit_tools
            .iter()
            .any(|t| t.eq_ignore_ascii_case(tool));
    if !is_edit {
        return;
    }
    let path = v
        .get("tool_input")
        .and_then(Value::as_object)
        .and_then(|pairs| {
            for wanted in [
                "file_path",
                "filepath",
                "notebook_path",
                "notebookpath",
                "path",
                "absolute_path",
                "absolutepath",
                "target_file",
                "targetfile",
            ] {
                for (k, val) in pairs {
                    if k.eq_ignore_ascii_case(wanted) {
                        if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            return Some(s);
                        }
                    }
                }
            }
            None
        })
        .unwrap_or("");
    if path.is_empty() {
        return;
    }
    let cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
    let (_, resolved) = mh_core::project::file_root(Path::new(path), Path::new(cwd), project);
    let rel = mh_core::config::normalize_match_path(&crate::memory::relative_path(
        project,
        &resolved.to_string_lossy(),
    ));
    if rel.is_empty() {
        return;
    }
    let file = crate::gates::agent_writes_file(state, session, agent);
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::io::Write;
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| writeln!(f, "{rel}"));
}

pub(super) fn load_agent_writes(
    state: &Path,
    session: &str,
    agent: &str,
) -> std::collections::BTreeSet<String> {
    let file = crate::gates::agent_writes_file(state, session, agent);
    std::fs::read_to_string(&file)
        .unwrap_or_default()
        .lines()
        .map(|l| mh_core::config::normalize_match_path(l.trim()))
        .filter(|l| !l.is_empty())
        .collect()
}

fn is_harness_owned_status_path(path: &str) -> bool {
    let norm = path.trim().trim_matches('"').replace('\\', "/");
    norm == ".swarmwork"
        || norm.starts_with(".swarmwork/")
        || norm == "_harness"
        || norm.starts_with("_harness/")
}

/// Inspect actual `git status --porcelain` (ignoring harness-owned `.swarmwork/`
/// handback saves) plus any SubagentStart baseline delta so shell-dirty disks
/// cannot forge `NEEDS_SCOPE_EXPANSION` with `disk_edit_status: "clean"` (`MH2-5`).
pub(super) fn git_worktree_is_dirty(
    project: &Path,
    v: &Value,
    state: &Path,
    session: &str,
    id: &str,
    timeout: Duration,
    run: &crate::brief::Runner,
) -> bool {
    let base_file = crate::gates::scope_baseline_file(state, session, id);
    if let Some((b_snap, b_files)) = crate::snapshot::load_scope_baseline(&base_file) {
        if let Some((now_snap, now_files)) = crate::snapshot::take_with_files(project, timeout, run)
        {
            let mutated = crate::snapshot::mutated_paths(
                Some(&b_snap),
                Some(&b_files),
                &now_snap,
                &now_files,
                project,
                timeout,
                run,
            );
            if mutated.iter().any(|p| !is_harness_owned_status_path(p)) {
                return true;
            }
        }
    }
    let mut dirs: Vec<PathBuf> = vec![project.to_path_buf()];
    if let Some(cwd) = v
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(cwd);
        if p.is_dir() && !crate::verdict::same_path(&p, project) {
            dirs.push(p);
        }
    }
    for dir in dirs {
        if let Ok(out) = run("git", &["status", "--porcelain"], &dir, timeout) {
            if out.code == Some(0) {
                for line in out.stdout.lines() {
                    if line.len() < 4 {
                        continue;
                    }
                    let path_part = line[3..].trim();
                    let actual = path_part
                        .rsplit_once(" -> ")
                        .map_or(path_part, |(_, rhs)| rhs);
                    if !actual.is_empty() && !is_harness_owned_status_path(actual) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(super) fn check_subagent_scope(
    cfg: &Config,
    project: &Path,
    v: &Value,
    session: &str,
    id: &str,
    kind: &str,
    deps: &Deps,
) -> Option<String> {
    if cfg.brief.protected.is_empty() && !crate::protect::spec_lock::summary(project).configured {
        return None;
    }
    let agent_name = subagent_name(kind, id);
    let base_file = crate::gates::scope_baseline_file(&deps.state, session, id);
    let writes_file = crate::gates::agent_writes_file(&deps.state, session, id);
    if v.get("stop_hook_active").and_then(Value::as_bool) == Some(true) {
        let _ = std::fs::remove_file(&base_file);
        let _ = std::fs::remove_file(&writes_file);
        return None;
    }
    let own_writes = load_agent_writes(&deps.state, session, id);
    let mut own_protected = Vec::new();
    let mut others_protected = Vec::new();
    if let Some((b_snap, b_files)) = crate::snapshot::load_scope_baseline(&base_file) {
        let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
        let mut tree_mutated: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        if let Some((now_snap, now_files)) =
            crate::snapshot::take_with_files(project, timeout, deps.run)
        {
            for p in crate::snapshot::mutated_paths(
                Some(&b_snap),
                Some(&b_files),
                &now_snap,
                &now_files,
                project,
                timeout,
                deps.run,
            ) {
                tree_mutated.insert(mh_core::config::normalize_match_path(&p));
            }
        }
        for p in &tree_mutated {
            if let Some((pat, rel, src)) =
                crate::protect::matched_protection(cfg, project, Path::new(p))
            {
                let entry = format!("{rel} (matches {src} `{pat}`)");
                if own_writes.contains(&rel) || own_writes.contains(p) {
                    own_protected.push(entry);
                } else {
                    others_protected.push(entry);
                }
            }
        }
    }
    for p in &own_writes {
        if let Some((pat, rel, src)) =
            crate::protect::matched_protection(cfg, project, Path::new(p))
        {
            let entry = format!("{rel} (matches {src} `{pat}`)");
            if !own_protected.contains(&entry) {
                own_protected.push(entry);
            }
        }
    }
    if !others_protected.is_empty() {
        let label = if kind.is_empty() { "subagent" } else { kind };
        crate::handback::tell_lead(
            &deps.state,
            session,
            &format!(
                "- Protected file(s) changed while `{agent_name}` ({label}, agent id {id}) ran (not written by its own tool calls): {}",
                others_protected.join(", ")
            ),
        );
    }
    if own_protected.is_empty() {
        let _ = std::fs::remove_file(&base_file);
        let _ = std::fs::remove_file(&writes_file);
        return None;
    }
    Some(format!(
        "Mem-Harness (SubagentStop protected-file check): your tool calls modified brief.protected file(s): {}. Revert unauthorized changes or report this to the lead.",
        own_protected.join(", ")
    ))
}
