//! Praxis External-RSI lifecycle hook integration (`SessionStart`,
//! `SubagentStart`, `Stop`, `SubagentStop`, and `harness_template`).
//!
//! All calls pass `PRAXIS_DIR` and sibling store environment variables via
//! [`Config::launch`], stay strictly inside `BRIEF_ROOM` (9,500 chars), and
//! degrade silently when the `praxis` binary is missing, times out, or exits
//! non-zero â€” never raising hook errors or blocking `Stop` / `SubagentStop`.

use crate::ready::Runner;
use crate::run::run_command_env;
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default byte budget requested from `praxis select --budget-bytes`.
pub const SELECT_BUDGET_BYTES: usize = 2400;

/// Inputs to the Praxis start-hook call site (`SessionStart` / `SubagentStart`).
pub struct StartInput<'a> {
    pub session: &'a str,
    pub agent_id: &'a str,
    pub role: &'a str,
    pub files: &'a [String],
    pub model_id: Option<&'a str>,
    pub host: &'a str,
    pub max_chars: usize,
}

/// Inputs to the Praxis stop-hook call site (`Stop` / `SubagentStop`).
pub struct StopInput<'a> {
    pub session: &'a str,
    pub agent_id: &'a str,
    pub agent_name: &'a str,
    pub role: &'a str,
    pub host: &'a str,
    pub abnormal: bool,
    /// True when this turn had real engineering activity (file edits, commits,
    /// or test runs). Plain chat turns with no injected lessons skip `praxis ingest`.
    pub had_activity: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct EpisodeBinding {
    episode_token: String,
    injected_lessons: Vec<String>,
    injected_oracles: Vec<String>,
    canary_arm: String,
    role: String,
    model_id: String,
    files: Vec<String>,
}

fn clean(s: &str) -> String {
    s.chars()
        .take(100)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn session_key(session: &str) -> &str {
    let s = session.trim();
    if s.is_empty() {
        "default"
    } else {
        s
    }
}

fn agent_key(agent_id: &str) -> &str {
    let s = agent_id.trim();
    if s.is_empty() {
        "main"
    } else {
        s
    }
}

fn binding_file(state: &Path, session: &str, agent_id: &str) -> PathBuf {
    crate::quiet::session_dir(state, session_key(session))
        .join(format!("{}.praxis-ep.json", clean(agent_key(agent_id))))
}

fn str_array(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| Value::str(s.clone())).collect())
}

fn read_str_array(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn save_binding(state: &Path, session: &str, agent_id: &str, b: &EpisodeBinding) {
    let path = binding_file(state, session, agent_id);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let val = Value::obj(vec![
        ("episode_token", Value::str(b.episode_token.clone())),
        ("injected_lessons", str_array(&b.injected_lessons)),
        ("injected_oracles", str_array(&b.injected_oracles)),
        ("canary_arm", Value::str(b.canary_arm.clone())),
        ("role", Value::str(b.role.clone())),
        ("model_id", Value::str(b.model_id.clone())),
        ("files", str_array(&b.files)),
    ]);
    let _ = std::fs::write(&path, val.to_json());
}

fn take_binding(state: &Path, session: &str, agent_id: &str) -> Option<EpisodeBinding> {
    let path = binding_file(state, session, agent_id);
    let raw = std::fs::read_to_string(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let v = mh_json::parse(raw.trim()).ok()?;
    let field = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    Some(EpisodeBinding {
        episode_token: field("episode_token"),
        injected_lessons: read_str_array(&v, "injected_lessons"),
        injected_oracles: read_str_array(&v, "injected_oracles"),
        canary_arm: field("canary_arm"),
        role: field("role"),
        model_id: field("model_id"),
        files: read_str_array(&v, "files"),
    })
}

fn praxis_cli_and_env(cfg: &Config, project: &Path) -> Option<(String, Vec<(String, String)>)> {
    if cfg.brief.praxis_mode == "off" {
        return None;
    }
    let spec = cfg.backend("praxis")?;
    let cli = spec
        .ready
        .as_ref()
        .and_then(|r| r.command.first())
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("praxis")
        .to_string();
    let (_, mut env) = cfg.launch(spec, project);
    if !env.iter().any(|(k, _)| k == "TRAMMEL_DB_PATH") {
        if let Some(tdir) = cfg.storage_dir("trammel", project) {
            env.push((
                "TRAMMEL_DB_PATH".into(),
                tdir.to_string_lossy().into_owned(),
            ));
        }
    }
    Some((cli, env))
}

fn hook_timeout(cfg: &Config) -> Duration {
    Duration::from_secs(cfg.brief.command_timeout_s.clamp(1, 5))
}

fn extract_ids(v: &Value, objects_key: &str, flat_key: &str, include_stamp: bool) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = v.get(objects_key).and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                out.push(id.to_string());
            } else if let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let stamp = if include_stamp {
                    item.get("stamp")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| s.starts_with("sha256-"))
                } else {
                    None
                };
                match stamp {
                    Some(st) => out.push(format!("{id}@{st}")),
                    None => out.push(id.to_string()),
                }
            }
        }
    }
    if out.is_empty() {
        out = read_str_array(v, flat_key);
    }
    out
}

fn parse_select_json(stdout: &str) -> Option<(EpisodeBinding, String, bool)> {
    let trimmed = stdout.trim();
    let v = mh_json::parse(trimmed)
        .ok()
        .or_else(|| trimmed.lines().find_map(|l| mh_json::parse(l.trim()).ok()))?;
    v.as_object()?;
    let token = v
        .get("episode_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let brief_fenced = v
        .get("brief_fenced")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let canary_arm = v
        .get("canary_arm")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let has_candidates = v
        .get("candidates")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let binding = EpisodeBinding {
        episode_token: token,
        injected_lessons: extract_ids(&v, "lessons", "injected_lessons", true),
        injected_oracles: extract_ids(&v, "oracles", "injected_oracles", false),
        canary_arm,
        role: String::new(),
        model_id: String::new(),
        files: Vec::new(),
    };
    Some((binding, brief_fenced, has_candidates))
}

const TRIM_TAIL: &str = "more Praxis lines trimmed; call praxis_select for the rest)";

fn has_content_line<'a>(mut lines: impl Iterator<Item = &'a str>) -> bool {
    lines.any(|l| {
        let t = l.trim();
        !t.is_empty() && t != "<stored-data>" && t != "</stored-data>" && !t.ends_with(TRIM_TAIL)
    })
}

fn fit_section(token: &str, brief_fenced: &str, max_chars: usize) -> Option<String> {
    const OPEN: &str = "<stored-data>";
    const CLOSE: &str = "</stored-data>";
    if brief_fenced.is_empty() || max_chars == 0 {
        return None;
    }
    let heading = format!("## Praxis (episode: {token})");
    let full = format!("{heading}\n{brief_fenced}");
    if mh_core::text::js_len(&full) <= max_chars {
        return Some(full);
    }
    let note = |n: usize| format!("- ({n} {TRIM_TAIL}");
    if let Some(inner) = brief_fenced
        .strip_prefix(OPEN)
        .and_then(|s| s.strip_suffix(CLOSE))
    {
        let inner = inner.trim_matches('\n');
        if inner.trim().is_empty() {
            return None;
        }
        let prefix = format!("{heading}\n{OPEN}\n");
        let suffix = format!("\n{CLOSE}");
        let overhead = mh_core::text::js_len(&prefix) + mh_core::text::js_len(&suffix);
        if max_chars <= overhead {
            return None;
        }
        let fitted = mh_core::text::whole_lines(inner, max_chars - overhead, &note);
        if !has_content_line(fitted.lines()) {
            return None;
        }
        let res = format!("{prefix}{fitted}{suffix}");
        return (mh_core::text::js_len(&res) <= max_chars).then_some(res);
    }
    let fitted = mh_core::text::whole_lines_fenced(&full, max_chars, &note);
    if !has_content_line(fitted.lines().skip(1)) {
        return None;
    }
    (mh_core::text::js_len(&fitted) <= max_chars).then_some(fitted)
}

/// Start-hook call site (`SessionStart` / `SubagentStart`): queries `praxis select`,
/// persists `(episode_token, injected_lessons)` under `state` keyed by `(session, agent_id)`,
/// and returns a compact fenced section fitted strictly within `input.max_chars`.
///
/// Degrades silently (`None`) if `praxis_mode == "off"`, the `praxis` binary is missing,
/// or the command fails/times out.
pub fn on_start_with(
    cfg: &Config,
    project: &Path,
    state: &Path,
    input: &StartInput<'_>,
    run: &Runner<'_>,
) -> Option<String> {
    let (cli, env) = praxis_cli_and_env(cfg, project)?;
    let role = if input.role.trim().is_empty() {
        "general"
    } else {
        input.role.trim()
    };
    let mut args: Vec<String> = vec![
        "select".into(),
        "--role".into(),
        role.into(),
        "--budget-bytes".into(),
        SELECT_BUDGET_BYTES.to_string(),
        "--json".into(),
    ];
    if !input.host.trim().is_empty() {
        args.push("--host".into());
        args.push(input.host.trim().into());
    }
    let files: Vec<String> = input
        .files
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
        .map(str::to_string)
        .collect();
    if !files.is_empty() {
        args.push("--files".into());
        args.push(files.join(","));
    }
    let model = input
        .model_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    if !model.is_empty() {
        args.push("--model-id".into());
        args.push(model.into());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run(&cli, &arg_refs, project, hook_timeout(cfg), &env).ok()?;
    if out.code != Some(0) {
        return None;
    }
    let (mut binding, brief_fenced, has_candidates) = parse_select_json(&out.stdout)?;
    binding.role = role.to_string();
    binding.model_id = model.to_string();
    binding.files = files;
    let has_content = !binding.injected_lessons.is_empty()
        || !binding.injected_oracles.is_empty()
        || has_candidates;
    let cap = input.max_chars;
    let section = if has_content {
        fit_section(&binding.episode_token, &brief_fenced, cap)
    } else {
        None
    };
    if section.is_none() {
        binding.injected_lessons.clear();
        binding.injected_oracles.clear();
        binding.canary_arm.clear();
    }
    save_binding(state, input.session, input.agent_id, &binding);
    section
}

/// Stop-hook call site (`Stop` / `SubagentStop`): loads & clears the persisted episode
/// binding for `(session, agent_id)`, runs `praxis ingest` (`--from-siblings` on normal
/// stop or `--terminated-abnormally` on failure/timeout/`DISPOSED`, with `--shadow` in
/// shadow mode), and follows with `praxis distill --json` and `praxis evaluate --json`
/// in `canary` and `autonomous` modes.
///
/// Never returns an error and never blocks `Stop` / `SubagentStop`.
pub fn on_stop_with(
    cfg: &Config,
    project: &Path,
    state: &Path,
    input: &StopInput<'_>,
    run: &Runner<'_>,
) {
    let Some((cli, env)) = praxis_cli_and_env(cfg, project) else {
        return;
    };
    let binding = take_binding(state, input.session, input.agent_id);
    // Code review finding 2 & CROSS.md praxis 09:20: do not append empty
    // failing episodes on main-agent turns after the binding is consumed or
    // when nothing happened in the turn.
    let has_injected = binding
        .as_ref()
        .is_some_and(|b| !b.injected_lessons.is_empty() || !b.injected_oracles.is_empty());
    if !input.abnormal && !input.had_activity && !has_injected {
        return;
    }
    let mut args: Vec<String> = vec!["ingest".into()];
    if input.abnormal {
        args.push("--terminated-abnormally".into());
    } else {
        args.push("--from-siblings".into());
    }
    args.push("--json".into());
    if cfg.brief.praxis_mode == "shadow" {
        args.push("--shadow".into());
    }
    let agent_name = input.agent_name.trim();
    if !agent_name.is_empty() {
        args.push("--agent-id".into());
        args.push(agent_name.into());
    }
    let role = if !input.role.trim().is_empty() {
        input.role.trim().to_string()
    } else {
        binding
            .as_ref()
            .map(|b| b.role.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "general".to_string())
    };
    args.push("--role".into());
    args.push(role);
    if !input.host.trim().is_empty() {
        args.push("--host".into());
        args.push(input.host.trim().into());
    }
    if let Some(b) = binding {
        if !b.episode_token.is_empty() {
            args.push("--episode-token".into());
            args.push(b.episode_token);
        }
        if !b.injected_lessons.is_empty() {
            args.push("--injected-lessons".into());
            args.push(b.injected_lessons.join(","));
        }
        if !b.injected_oracles.is_empty() {
            args.push("--injected-oracles".into());
            args.push(b.injected_oracles.join(","));
        }
        if !b.canary_arm.is_empty() {
            args.push("--canary-arm".into());
            args.push(b.canary_arm);
        }
        if !b.model_id.is_empty() {
            args.push("--model-id".into());
            args.push(b.model_id);
        }
        if !b.files.is_empty() {
            args.push("--files".into());
            args.push(b.files.join(","));
        }
    }
    let timeout = hook_timeout(cfg);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let res = run(&cli, &arg_refs, project, timeout, &env);
    let kept = match &res {
        Ok(out) if out.code == Some(0) => mh_json::parse(out.stdout.trim())
            .ok()
            .and_then(|v| v.get("kept").and_then(Value::as_bool))
            .unwrap_or(true),
        _ => false,
    };
    if kept && matches!(cfg.brief.praxis_mode.as_str(), "canary" | "autonomous") {
        let _ = run(&cli, &["distill", "--json"], project, timeout, &env);
        let _ = run(&cli, &["evaluate", "--json"], project, timeout, &env);
    }
}

/// Optional Praxis section for `harness_template`: invokes `praxis select`
/// with externalized `PRAXIS_DIR` and returns a compact section only when
/// at least one lesson or oracle matched (keeping empty repos clean).
pub fn template_section(cfg: &Config, project: &Path, role: &str) -> Option<String> {
    template_section_with(cfg, project, role, &run_command_env)
}

fn template_section_with(
    cfg: &Config,
    project: &Path,
    role: &str,
    run: &Runner<'_>,
) -> Option<String> {
    let (cli, env) = praxis_cli_and_env(cfg, project)?;
    let role = if role.trim().is_empty() {
        "general"
    } else {
        role.trim()
    };
    let budget = SELECT_BUDGET_BYTES.to_string();
    let args = [
        "select",
        "--role",
        role,
        "--budget-bytes",
        &budget,
        "--json",
    ];
    let out = run(&cli, &args, project, hook_timeout(cfg), &env).ok()?;
    if out.code != Some(0) {
        return None;
    }
    let (binding, brief_fenced, has_candidates) = parse_select_json(&out.stdout)?;
    if binding.injected_lessons.is_empty() && binding.injected_oracles.is_empty() && !has_candidates
    {
        return None;
    }
    fit_section(&binding.episode_token, &brief_fenced, SELECT_BUDGET_BYTES)
}

#[cfg(test)]
#[path = "praxis_tests.rs"]
mod tests;
