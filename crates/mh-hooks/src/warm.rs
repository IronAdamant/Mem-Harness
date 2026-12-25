//! Non-blocking background pre-warming (`--warm`) for installed code indexers
//! (`stele`, `wikifier`, `chisel`, `atlas`) at `SessionStart`.
//!
//! Strictly refuses `$HOME` and filesystem roots so cold-start pre-warming can
//! never crawl a user's home directory. Uses a short per-project cooldown stamp
//! to prevent process storms across rapid hook invocations.

use mh_core::{project, storage, Config};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Backends eligible for detached background `--warm` at `SessionStart`.
pub const WARM_BACKENDS: &[&str] = &["stele", "wikifier", "chisel", "atlas"];

/// Minimum interval (seconds) between automatic background warm triggers per project.
const COOLDOWN_SECS: u64 = 60;

/// One planned background warm command ready to spawn detached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarmPlan {
    pub backend: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Compute the detached `--warm` commands for every installed indexer configured
/// in `cfg` for `project_root`.
///
/// Returns an empty list if `project_root` is `$HOME`, a filesystem root, or
/// does not exist on disk.
pub fn plan_warm(cfg: &Config, project_root: &Path) -> Vec<WarmPlan> {
    if project::is_refused_root(project_root) || !project_root.is_dir() {
        return Vec::new();
    }
    let root_str = project_root.to_string_lossy().into_owned();
    let mut plans = Vec::new();
    for name in WARM_BACKENDS {
        let Some(spec) = cfg.backend(name) else {
            continue;
        };
        let cli = spec
            .ready
            .as_ref()
            .and_then(|r| r.command.first())
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(spec.command.as_str());
        let Some(program) = project::find_command(cli, project_root) else {
            continue;
        };
        let (_, env) = cfg.launch(spec, project_root);
        plans.push(WarmPlan {
            backend: (*name).to_string(),
            program,
            args: vec!["--warm".into(), "--project-root".into(), root_str.clone()],
            env,
        });
    }
    plans
}

fn stamp_path(state: &Path, project_root: &Path) -> PathBuf {
    state.join(format!("warm-{}.stamp", storage::project_id(project_root)))
}

fn within_cooldown(stamp: &Path, now: u64) -> bool {
    let Ok(raw) = std::fs::read_to_string(stamp) else {
        return false;
    };
    let Ok(prev) = raw.trim().parse::<u64>() else {
        return false;
    };
    now.saturating_sub(prev) < COOLDOWN_SECS
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Fire detached, non-blocking background `--warm` processes for every installed
/// indexer scoped to `project_root`.
///
/// Never blocks the hook, never holds inherited stdio handles open, and never
/// runs against `$HOME` or a filesystem root. Skipped when `MEM_HARNESS_NO_WARM=1`.
pub fn trigger_background_warm(cfg: &Config, project_root: &Path, state: &Path) -> usize {
    if std::env::var("MEM_HARNESS_NO_WARM")
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "yes"))
    {
        return 0;
    }
    if project::is_refused_root(project_root) || !project_root.is_dir() {
        return 0;
    }
    let now = now_secs();
    let stamp = stamp_path(state, project_root);
    if within_cooldown(&stamp, now) {
        return 0;
    }
    let plans = plan_warm(cfg, project_root);
    if plans.is_empty() {
        return 0;
    }
    if let Some(parent) = stamp.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&stamp, format!("{now}\n"));

    let mut launched = 0usize;
    for plan in plans {
        let mut cmd = Command::new(&plan.program);
        mh_core::git_exec::scrub_git_env(&mut cmd);
        cmd.args(&plan.args)
            .current_dir(project_root)
            .envs(plan.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if cmd.spawn().is_ok() {
            launched += 1;
        }
    }
    launched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_home_and_filesystem_roots_for_warm() {
        let cfg = Config::builtin();
        assert!(plan_warm(&cfg, Path::new("/")).is_empty());
        assert!(plan_warm(&cfg, Path::new(r"C:\Users\miko5")).is_empty());
        if let Some(home) = project::home() {
            assert!(plan_warm(&cfg, &home).is_empty());
        }
    }
}
