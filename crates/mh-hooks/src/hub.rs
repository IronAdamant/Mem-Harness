//! CoordinationHub wiring (Sigillum, docs/WIRING.md in that repository):
//! the write gate (PreToolUse), `main` registered as the root agent at
//! session start, and the plan/open-work sections of the brief.

#[path = "hub_paths.rs"]
mod hub_paths;
#[path = "hub_plan.rs"]
mod hub_plan;
#[cfg(test)]
#[path = "hub_tests.rs"]
mod tests;

use hub_paths::{extract_edit_paths, find_arg_ci};
pub use hub_paths::{is_valid_pre_tool_json, is_valid_pre_tool_json_for};
pub use hub_plan::{done_seal, open_work_lines, plan_lines, register_main, StillOpen, OPEN_SHOWN};

use crate::brief::Runner;
use crate::run::CmdOut;
use mh_core::{identity::subagent_name, project, BackendSpec, Config};
use mh_json::Value;
use std::path::Path;
use std::time::Duration;

/// The backend this module talks to.
pub const HUB: &str = "hub";

/// The edit/delete/patch tools the gate checks (Claude Code & AGY names).
pub const GATE_TOOLS: [&str; 7] = [
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "delete_file",
    "remove_file",
    "apply_patch",
];

/// The `install` matcher for Claude Code's `PreToolUse` entry.
pub const GATE_MATCHER: &str = "Write|Edit|MultiEdit|NotebookEdit|Bash|Agent|Task|SendMessage|mcp__mem-harness__harness_measure|mcp__mem-harness__harness_call|mcp__mem-harness__legatus_.*|delete_file|remove_file|apply_patch";

/// The first CoordinationHub with `gate`, `plan` and the seal tools.
pub const SINCE: &str = "1.5.0";

const GATE_TIMEOUT: Duration = Duration::from_secs(5);
const WARNED_FILE: &str = ".hub-gate-warned";

/// The hub backend, when configured.
pub fn backend(cfg: &Config) -> Option<&BackendSpec> {
    cfg.backend(HUB)
}

/// The hub's CLI: the program of its `ready` command, else its server program.
pub fn program(cfg: &Config) -> Option<String> {
    let b = backend(cfg)?;
    b.ready
        .as_ref()
        .and_then(|r| r.command.first().cloned())
        .or_else(|| Some(b.command.clone()))
        .filter(|p| !p.is_empty())
}

/// The store flag a backend's CLI takes, when its `storage` setting passes
/// the store as a flag (the hub's `--storage-dir`).
pub fn store_flag(cfg: &Config, program: &str, root: &Path) -> Vec<String> {
    let Some(b) = cfg.backend_of_cli(program).or_else(|| {
        backend(cfg).filter(|b| Path::new(&b.command).file_stem() == Path::new(program).file_stem())
    }) else {
        return Vec::new();
    };
    match (&b.storage, cfg.storage_dir(&b.name, root)) {
        (Some(st), Some(dir)) if !st.arg.is_empty() => {
            vec![st.arg.clone(), dir.to_string_lossy().into_owned()]
        }
        _ => Vec::new(),
    }
}

/// The harness name of the agent a hook event is about: the sub-agent's
/// name when the input carries an `agent_id`, else the main agent's.
pub fn agent_of(cfg: &Config, v: &Value) -> String {
    let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim();
    let id = field("agent_id");
    if id.is_empty() {
        cfg.main_agent.clone()
    } else {
        subagent_name(field("agent_type"), id)
    }
}

fn deny(reason: &str) -> String {
    Value::obj(vec![(
        "hookSpecificOutput",
        Value::obj(vec![
            ("hookEventName", Value::str("PreToolUse")),
            ("permissionDecision", Value::str("deny")),
            ("permissionDecisionReason", Value::str(reason)),
        ]),
    )])
    .to_json()
}

pub(super) fn one_line(s: &str, rest: &str) -> String {
    let safe = mh_core::text::neutralize_untrusted_inline(s);
    mh_core::text::shown(&safe, 300, rest)
}

pub(super) fn first_line(out: &CmdOut) -> String {
    out.stderr
        .lines()
        .chain(out.stdout.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| one_line(l, "hub_status"))
        .unwrap_or_else(|| format!("exit {:?} with no message", out.code))
}

pub(super) fn too_old(out: &CmdOut, word: &str) -> bool {
    out.code == Some(2) && out.stderr.contains(&format!("invalid choice: '{word}'"))
}

fn allow_warning(state: &Path, session: &str, why: &str) -> String {
    let key = if session.is_empty() {
        "no-session"
    } else {
        session
    };
    let dir = crate::quiet::session_dir(state, key);
    let mark = dir.join(WARNED_FILE);
    if mark.exists() {
        return "{}".to_string();
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&mark, b"1");
    let msg = format!(
        "Mem-Harness: edits are not checked against the CoordinationHub plan or locks this session ({why}); they are allowed."
    );
    eprintln!("{msg}");
    Value::obj(vec![("systemMessage", Value::str(msg))]).to_json()
}

/// PreToolUse for the edit tools (delegates to [`gate_with_harness`]).
pub fn gate(cfg: &Config, project: &Path, stdin: &str, state: &Path, run: &Runner) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    gate_with_harness(cfg, project, stdin, state, None, now, run)
}

/// [`gate`] with an optional shared harness directory (`deps.harness`) and clock
/// so per-diff reviewer verdicts, built-in system protections, subagent env
/// guards, and `brief.protected` are enforced.
pub fn gate_with_harness(
    cfg: &Config,
    project: &Path,
    stdin: &str,
    state: &Path,
    harness: Option<&Path>,
    now: u64,
    run: &Runner,
) -> String {
    // C1-CB-1 & C2-CB-4: NEVER fail open on unparseable, truncated, non-object,
    // over-depth (>256), or malformed/swapped `tool_name` / `tool_input` JSON stdin!
    let mut v = match mh_json::parse(stdin.trim()) {
        Ok(val) if val.as_object().is_some() => val,
        Ok(_) => {
            return deny("PreToolUse hook refused non-object JSON payload (fail-closed).");
        }
        Err(e) => {
            return deny(&format!(
                "PreToolUse hook refused malformed, truncated, or over-depth JSON payload (fail-closed): {e}"
            ));
        }
    };
    let tool = match v
        .get("tool_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(t) => t.to_string(),
        None => {
            return deny(
                "PreToolUse hook refused missing or non-string `tool_name` (fail-closed).",
            );
        }
    };
    let parsed_input = match crate::gates::parse_tool_args_object(v.get("tool_input")) {
        Ok(obj) => obj,
        Err(why) => {
            return deny(&format!(
                "PreToolUse hook refused malformed `tool_input` (fail-closed): {why}"
            ));
        }
    };
    v.set("tool_input", parsed_input);
    // 1. Per-diff reviewer dispatch gate & Zero-Reuse Ratchet.
    if let Some(reason) = crate::gates::check_dispatch_gate_in(cfg, project, harness, &v, now, run)
    {
        return deny(&reason);
    }
    let agent_id = v
        .get("agent_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let agent_type = v
        .get("agent_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let is_subagent = mh_core::is_subagent_env()
        || !agent_id.is_empty()
        || (!agent_type.is_empty()
            && !matches!(
                agent_type.to_ascii_lowercase().as_str(),
                "main" | "lead" | "coordinator"
            )
            && cfg.templates.role_for(agent_type) != Some("coordinator"));
    // 1b. Unwrap nested MCP wrapper calls fail-closed (depth > 3 denied) and
    //     never let a sub-agent call lead-only tools (`harness_measure`, `legatus_*`),
    //     whether directly or wrapped via `harness_call` / `call_mcp_tool` (`MR2-L-2`).
    let unwrapped_bare = match crate::gates::unwrap_tool_call_checked(&v) {
        Ok((bare, _)) => bare,
        Err(reason) => return deny(&reason),
    };
    if is_subagent {
        if unwrapped_bare == "harness_measure" {
            return deny(
                "harness_measure is for the lead only and does not show a sub-agent figures about itself.",
            );
        }
        if mh_core::is_lead_only_tool(&unwrapped_bare) {
            return deny(&format!(
                "{unwrapped_bare} is strictly lead-only and cannot be invoked by a sub-agent."
            ));
        }
    }
    let norm_tool = crate::gates::normalize_tool_name(&tool);
    // 2. Shell command guards (case-insensitive + camelCase/snake_case tool & key match).
    if crate::gates::is_shell_tool(&tool) {
        let raw_cmd = find_arg_ci(
            v.get("tool_input"),
            &["command", "commandline", "command_line", "cmd"],
        )
        .unwrap_or("");
        let cmd = crate::gates::unquote_json_str(raw_cmd);
        let cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
        if let Some(reason) = crate::protect::shell_command_denial_for(
            cfg,
            project,
            Path::new(cwd),
            &cmd,
            harness,
            is_subagent,
        ) {
            return deny(&reason);
        }
        return "{}".to_string();
    }
    let is_edit = GATE_TOOLS.iter().any(|t| {
        t.eq_ignore_ascii_case(&tool) || crate::gates::normalize_tool_name(t) == norm_tool
    }) || cfg.brief.edit_tools.iter().any(|t| {
        t.eq_ignore_ascii_case(&tool) || crate::gates::normalize_tool_name(t) == norm_tool
    }) || matches!(
        norm_tool.as_str(),
        "write_file"
            | "write_to_file"
            | "edit_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "delete_file"
            | "remove_file"
            | "apply_patch"
            | "multi_edit"
            | "notebook_edit"
    );
    if !is_edit {
        return "{}".to_string();
    }
    // 3. Optional Non-IC coordinator mode: deny direct file writes for coordinator/main.
    if cfg.brief.coordinator_non_ic {
        let is_coord = !mh_core::is_subagent_env()
            && (agent_id.is_empty() || cfg.templates.role_for(agent_type) == Some("coordinator"));
        if is_coord {
            return deny(
                "Non-IC coordinator mode: direct file writes are stripped; delegate code edits to a builder subagent.",
            );
        }
    }
    // 3b. C2-CB-3: when `.sigillum/spec-lock.manifest` exists and is damaged,
    //     fail closed on ALL mutating file tools.
    if let Some(reason) = crate::protect::spec_lock::damaged_denial(project) {
        return deny(&reason);
    }
    let paths = extract_edit_paths(&tool, v.get("tool_input"));
    if paths.is_empty() {
        return "{}".to_string();
    }
    let cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
    let mut resolved_targets = Vec::with_capacity(paths.len());
    for path in &paths {
        let (root, file) = project::file_root(Path::new(path), Path::new(cwd), project);
        if let Some(reason) = crate::protect::spec_lock::damaged_denial(&root) {
            return deny(&reason);
        }
        // 4. Built-in protections: user's signers dir (`~/.config/sigillum/`) and gate records.
        if crate::protect::is_sigillum_config_path(&file) {
            return deny(
                "writes under ~/.config/sigillum/ (the user's signers file) are blocked by built-in protection; only the user may edit allowed_signers.",
            );
        }
        if crate::verdict::is_record_path(&file, harness) {
            return deny(
                "writes to mem-harness gate verdicts/waivers are blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.",
            );
        }
        // 5. Actively enforce `brief.protected` + `.sigillum/spec-lock.manifest` + `.sigillum/allowlist.json`.
        if let Some((pat, rel, src)) = crate::protect::matched_protection(cfg, &root, &file)
            .or_else(|| crate::protect::matched_protection(cfg, project, &file))
        {
            return deny(&format!(
                "{rel}: blocked by {src} (`{pat}`); protected files cannot be edited autonomously."
            ));
        }
        if !crate::verdict::same_path(&root, project) {
            if let Ok(repo_cfg) = Config::load(&root) {
                if let Some((pat, rel, src)) =
                    crate::protect::matched_protection(&repo_cfg, &root, &file)
                {
                    return deny(&format!(
                        "{rel}: blocked by {src} (`{pat}`) in {}; protected files cannot be edited autonomously.",
                        root.display()
                    ));
                }
            }
        }
        resolved_targets.push((root, file));
    }
    let Some((root, file)) = resolved_targets.into_iter().next() else {
        return "{}".to_string();
    };
    let Some(program) = program(cfg) else {
        return "{}".to_string();
    };
    let session = v
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let agent = agent_of(cfg, &v);
    let mut args: Vec<String> = vec![
        "gate".into(),
        "--agent-id".into(),
        agent,
        "--json".into(),
        "--project-root".into(),
        root.to_string_lossy().into_owned(),
    ];
    args.extend(store_flag(cfg, &program, &root));
    args.push("--".into());
    args.push(file.to_string_lossy().into_owned());
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let timeout = GATE_TIMEOUT.min(Duration::from_secs(cfg.brief.command_timeout_s.max(1)));
    let out = match run(&program, &argv, &root, timeout) {
        Ok(o) => o,
        Err(e) => return allow_warning(state, session, &one_line(&e, "hub_status")),
    };
    if out.code == Some(0) {
        return "{}".to_string();
    }
    if too_old(&out, "gate") {
        return allow_warning(
            state,
            session,
            &format!("{program} has no gate command; upgrade CoordinationHub to {SINCE} or later"),
        );
    }
    let answer = mh_json::parse(out.stdout.trim()).ok();
    let denied = answer
        .as_ref()
        .is_some_and(|a| a.get("allow").and_then(Value::as_bool) == Some(false));
    if out.code == Some(1) && denied {
        let reason = answer
            .as_ref()
            .and_then(|a| a.get("reason"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_string)
            .or_else(|| {
                answer
                    .as_ref()
                    .and_then(|a| a.get("scope_violation"))
                    .map(|sv| format!("scope_violation: {}", sv.to_json()))
            })
            .unwrap_or_else(|| "CoordinationHub denies this write".to_string());
        return deny(&reason);
    }
    allow_warning(
        state,
        session,
        &format!("{program} gate failed: {}", first_line(&out)),
    )
}
