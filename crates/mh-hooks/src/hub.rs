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

use hub_paths::{extract_edit_paths, find_all_args_ci};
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
pub const GATE_TOOLS: [&str; 10] = [
    "Write",
    "Edit",
    "MultiEdit",
    "NotebookEdit",
    "delete_file",
    "remove_file",
    "move_file",
    "rename_file",
    "copy_file",
    "apply_patch",
];

/// The `install` matcher for Claude Code's `PreToolUse` entry.
pub const GATE_MATCHER: &str = "Write|Edit|MultiEdit|NotebookEdit|Bash|Agent|Task|SendMessage|mcp__mem-harness__harness_measure|mcp__mem-harness__harness_call|mcp__mem-harness__harness_verify_diff|mcp__mem-harness__legatus_.*|mcp__mem-harness__bilanx_run|mcp__mem-harness__bilanx_replay|mcp__mem-harness__praxis_oracle|delete_file|remove_file|move_file|rename_file|copy_file|apply_patch";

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
    let (unwrapped_bare, unwrapped_args) = match crate::gates::unwrap_tool_call_checked(&v) {
        Ok(pair) => pair,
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
    if matches!(
        unwrapped_bare.as_str(),
        "bilanx_run" | "bilanx_replay" | "harness_verify_diff"
    ) {
        let cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
        if let Some(ref b_args) = unwrapped_args {
            if let Some(reason) =
                bilanx_cmd_denial(cfg, project, Path::new(cwd), b_args, harness, is_subagent)
            {
                return deny(&reason);
            }
        }
    }
    if unwrapped_bare == "praxis_oracle" {
        if let Some(ref p_args) = unwrapped_args {
            if let Some(reason) = praxis_oracle_cmd_denial(p_args) {
                return deny(&reason);
            }
        }
    }
    let norm_tool = crate::gates::normalize_tool_name(&tool);
    // 2. Shell command guards (case-insensitive + camelCase/snake_case tool & key match).
    //    Inspect EVERY matching command key so `"command": "echo ok"` can never shadow `"CommandLine": "rm ..."`.
    if crate::gates::is_shell_tool(&tool) {
        let raw_cmds = find_all_args_ci(
            v.get("tool_input"),
            &["command", "commandline", "command_line", "cmd"],
        );
        let cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
        for raw_cmd in raw_cmds {
            let cmd = crate::gates::unquote_json_str(raw_cmd);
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
        }
        return "{}".to_string();
    }
    // 2b. AGY `run_workflow` (inline Python `Script` or local `ScriptPath`) and
    //     `manage_task` (`send_input` into background shell/REPL tasks).
    if norm_tool == "run_workflow" {
        let hook_cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
        let mut eff_cwds: Vec<String> = find_all_args_ci(v.get("tool_input"), &["cwd"])
            .into_iter()
            .map(crate::gates::unquote_json_str)
            .filter(|s| !s.trim().is_empty())
            .collect();
        if eff_cwds.is_empty() {
            eff_cwds.push(hook_cwd.to_string());
        }
        let scripts: Vec<String> = find_all_args_ci(v.get("tool_input"), &["script"])
            .into_iter()
            .map(crate::gates::unquote_json_str)
            .collect();
        let script_paths: Vec<String> =
            find_all_args_ci(v.get("tool_input"), &["script_path", "scriptpath"])
                .into_iter()
                .map(crate::gates::unquote_json_str)
                .collect();
        let wf_args_list: Vec<&Value> = v
            .get("tool_input")
            .and_then(Value::as_object)
            .map(|obj| {
                obj.iter()
                    .filter(|(k, _)| crate::gates::normalize_tool_name(k) == "args")
                    .map(|(_, val)| val)
                    .collect()
            })
            .unwrap_or_default();
        let arg_opts: Vec<Option<&Value>> = if wf_args_list.is_empty() {
            vec![None]
        } else {
            wf_args_list.into_iter().map(Some).collect()
        };
        for eff_cwd in &eff_cwds {
            for wf_args in &arg_opts {
                for script in &scripts {
                    if let Some(reason) = crate::protect::shell::workflow_script_denial_for(
                        cfg,
                        project,
                        Path::new(eff_cwd),
                        Some(script.as_str()),
                        None,
                        *wf_args,
                        harness,
                        is_subagent,
                    ) {
                        return deny(&reason);
                    }
                }
                for sp in &script_paths {
                    if let Some(reason) = crate::protect::shell::workflow_script_denial_for(
                        cfg,
                        project,
                        Path::new(eff_cwd),
                        None,
                        Some(sp.as_str()),
                        *wf_args,
                        harness,
                        is_subagent,
                    ) {
                        return deny(&reason);
                    }
                }
                if scripts.is_empty() && script_paths.is_empty() && wf_args.is_some() {
                    if let Some(reason) = crate::protect::shell::workflow_script_denial_for(
                        cfg,
                        project,
                        Path::new(eff_cwd),
                        None,
                        None,
                        *wf_args,
                        harness,
                        is_subagent,
                    ) {
                        return deny(&reason);
                    }
                }
            }
        }
        return "{}".to_string();
    }
    if norm_tool == "manage_task" {
        let session = v
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let actions: Vec<String> = find_all_args_ci(v.get("tool_input"), &["action"])
            .into_iter()
            .map(crate::gates::unquote_json_str)
            .collect();
        let mut task_ids: Vec<String> =
            find_all_args_ci(v.get("tool_input"), &["task_id", "taskid", "id"])
                .into_iter()
                .map(crate::gates::unquote_json_str)
                .collect();
        if task_ids.is_empty() {
            task_ids.push(String::new());
        }
        let inputs = raw_task_inputs(v.get("tool_input"));
        let is_kill_only = inputs.is_empty()
            && actions.iter().any(|a| a.eq_ignore_ascii_case("kill"))
            && !actions
                .iter()
                .any(|a| crate::gates::normalize_tool_name(a) == "send_input");
        for task_id in &task_ids {
            let tail_path = task_input_tail_path(harness, state, session, task_id);
            if let Some(dir) = tail_path.parent() {
                sweep_stale_task_tails(dir);
            }
            if is_kill_only {
                let _ = std::fs::remove_file(&tail_path);
                let _ = std::fs::remove_file(tail_path.with_extension("lock"));
                let _ = std::fs::remove_file(tail_path.with_extension("lock.reap"));
                continue;
            }
            if inputs.is_empty() {
                continue;
            }
            let cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
            let cwd_path = Path::new(cwd);
            let protections_active =
                crate::protect::shell::has_repo_protections(cfg, project, cwd_path)
                    || is_subagent
                    || mh_core::is_subagent_env();
            for raw_input in &inputs {
                if has_tty_line_edit_control_chars(raw_input) && protections_active {
                    return deny(
                        "manage_task send_input containing TTY control characters (e.g. \\x01/\\x08/\\x15/\\x17/\\x1b/\\x7f or bare \\r) is blocked when protections are active; send plain text.",
                    );
                }
            }
            let tail_lock = match TaskTailLock::acquire(&tail_path) {
                Ok(lock) => Some(lock),
                Err(why) => {
                    if protections_active {
                        return deny(&format!(
                            "manage_task send_input could not acquire tail lock (fail-closed): {why}"
                        ));
                    }
                    None
                }
            };
            let mut cur_tail = if tail_lock.is_some() {
                read_task_input_tail(&tail_path)
            } else {
                String::new()
            };
            for raw_input in &inputs {
                let normalized_input = strip_tty_control_chars(raw_input);
                if protections_active && unfinished_line_exceeds_limit(&cur_tail, &normalized_input)
                {
                    return deny(
                        "manage_task send_input unfinished line exceeds 4096-byte inspection limit without a newline (fail-closed); terminate lines with `\\n`.",
                    );
                }
                let boundary = build_task_input_boundary(&cur_tail, &normalized_input);
                if let Some(reason) = task_input_sensitive_ref_denial(
                    &normalized_input,
                    &boundary,
                    protections_active,
                )
                .or_else(|| {
                    crate::protect::shell_command_denial_for(
                        cfg,
                        project,
                        cwd_path,
                        &normalized_input,
                        harness,
                        is_subagent,
                    )
                })
                .or_else(|| {
                    crate::protect::shell::script_body_denial_for(
                        cfg,
                        project,
                        cwd_path,
                        &normalized_input,
                        harness,
                        is_subagent,
                    )
                })
                .or_else(|| {
                    (!boundary.is_empty())
                        .then(|| {
                            crate::protect::shell_command_denial_for(
                                cfg,
                                project,
                                cwd_path,
                                &boundary,
                                harness,
                                is_subagent,
                            )
                            .or_else(|| {
                                crate::protect::shell::script_body_denial_for(
                                    cfg,
                                    project,
                                    cwd_path,
                                    &boundary,
                                    harness,
                                    is_subagent,
                                )
                            })
                        })
                        .flatten()
                }) {
                    return deny(&reason);
                }
                cur_tail = next_task_input_tail(&cur_tail, &normalized_input);
            }
            if tail_lock.is_some() {
                write_task_input_tail_raw(&tail_path, &cur_tail);
            }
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
            | "move_file"
            | "rename_file"
            | "copy_file"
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
        // 5b. Block deleting/replacing ancestor directories of protected or spec-locked files.
        if let Some(reason) = ancestor_protection_denial(cfg, project, &root, &file) {
            return deny(&reason);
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

fn ancestor_protection_denial(
    cfg: &Config,
    project: &Path,
    root: &Path,
    file: &Path,
) -> Option<String> {
    let rel_under = |base: &Path, target: &Path| -> Option<String> {
        let strip = |b: &Path, t: &Path| {
            if t == b || b.starts_with(t) {
                return Some(".".to_string());
            }
            t.strip_prefix(b).ok().map(|p| {
                let s = p.to_string_lossy().replace('\\', "/");
                if s.is_empty() {
                    ".".to_string()
                } else {
                    s
                }
            })
        };
        let cb = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
        let ct = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
        strip(base, target).or_else(|| strip(&cb, &ct))
    };
    for (c, base) in [(cfg, root), (cfg, project)] {
        if let Some(rel) = rel_under(base, file) {
            if let Some((dir, locked)) =
                crate::protect::spec_lock::ancestor_of_protected(c, base, &rel)
            {
                return Some(format!(
                    "{dir}: blocked — directory contains protected/locked path `{locked}`; ancestor directories of protected files cannot be deleted or modified autonomously."
                ));
            }
        }
    }
    if !crate::verdict::same_path(root, project) {
        if let Ok(repo_cfg) = Config::load(root) {
            if let Some(rel) = rel_under(root, file) {
                if let Some((dir, locked)) =
                    crate::protect::spec_lock::ancestor_of_protected(&repo_cfg, root, &rel)
                {
                    return Some(format!(
                        "{dir}: blocked — directory contains protected/locked path `{locked}` in {}; ancestor directories of protected files cannot be deleted or modified autonomously.",
                        root.display()
                    ));
                }
            }
        }
    }
    None
}

/// Validate `ref_cmd` / `target_cmd` arguments for `bilanx_run`, `bilanx_replay`,
/// and `harness_verify_diff` (shared by PreToolUse hooks, `run_workflow` guards,
/// and `mh-proxy`'s `harness_verify_diff` facade).
pub fn bilanx_cmd_denial(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    args: &Value,
    harness: Option<&Path>,
    is_subagent: bool,
) -> Option<String> {
    let obj = args.as_object()?;
    let is_banned_stem = |raw_tok: &str| -> bool {
        let norm = raw_tok.replace('\\', "/");
        let base = norm
            .rsplit('/')
            .next()
            .unwrap_or(&norm)
            .to_ascii_lowercase();
        let stem = base
            .strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".cmd"))
            .or_else(|| base.strip_suffix(".bat"))
            .or_else(|| base.strip_suffix(".com"))
            .unwrap_or(&base);
        matches!(
            stem,
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "ksh"
                | "csh"
                | "tcsh"
                | "fish"
                | "cmd"
                | "powershell"
                | "pwsh"
                | "python"
                | "python3"
                | "python2"
                | "node"
                | "deno"
                | "bun"
                | "ruby"
                | "perl"
                | "php"
                | "osascript"
                | "swift"
                | "awk"
                | "gawk"
                | "mawk"
                | "nawk"
                | "sed"
                | "gsed"
                | "find"
                | "tee"
                | "sqlite3"
                | "env"
                | "sudo"
                | "su"
                | "doas"
                | "runuser"
                | "busybox"
                | "xargs"
                | "script"
                | "arch"
                | "nice"
                | "nohup"
                | "caffeinate"
                | "xcrun"
                | "timeout"
                | "gtimeout"
                | "time"
                | "setsid"
                | "stdbuf"
                | "flock"
                | "ionice"
                | "taskset"
                | "chrt"
                | "sandbox-exec"
                | "watch"
                | "strace"
                | "ltrace"
                | "gdb"
                | "lldb"
                | "dtruss"
                | "command"
                | "builtin"
                | "exec"
                | "make"
                | "open"
                | "launchctl"
                | "rm"
                | "grm"
                | "rmdir"
                | "mv"
                | "gmv"
                | "cp"
                | "gcp"
                | "dd"
                | "ln"
                | "unlink"
                | "chmod"
                | "chown"
                | "curl"
                | "wget"
                | "ditto"
                | "tar"
                | "gtar"
                | "rsync"
                | "git"
                | "ssh"
                | "ssh-keygen"
                | "sigillum"
                | "legatus"
                | "mem-harness"
                | "adsertio"
                | "fabrica"
                | "praxis"
                | "praxis-mcp"
                | "bilanx"
                | "bilanx-mcp"
                | "chisel"
                | "chisel-mcp"
                | "certum"
                | "limes"
                | "trammel"
                | "probatio"
                | "relatum"
                | "libellus"
                | "mnema"
                | "atlas"
                | "stele-context"
                | "wikifier"
                | "vigil"
                | "lua"
                | "tclsh"
                | "wish"
                | "expect"
        ) || is_versioned_stem(stem, "python")
            || is_versioned_stem(stem, "perl")
            || is_versioned_stem(stem, "ruby")
            || is_versioned_stem(stem, "php")
            || is_versioned_stem(stem, "lua")
            || is_versioned_stem(stem, "bash")
            || is_versioned_stem(stem, "zsh")
            || is_versioned_stem(stem, "tclsh")
    };
    let is_exec_wrapper = |raw_tok: &str| -> bool {
        let norm = raw_tok.replace('\\', "/");
        let base = norm
            .rsplit('/')
            .next()
            .unwrap_or(&norm)
            .to_ascii_lowercase();
        let stem = base
            .strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".cmd"))
            .or_else(|| base.strip_suffix(".bat"))
            .or_else(|| base.strip_suffix(".com"))
            .unwrap_or(&base);
        matches!(
            stem,
            "env"
                | "sudo"
                | "su"
                | "doas"
                | "runuser"
                | "busybox"
                | "xargs"
                | "script"
                | "arch"
                | "nice"
                | "nohup"
                | "caffeinate"
                | "xcrun"
                | "timeout"
                | "gtimeout"
                | "time"
                | "setsid"
                | "stdbuf"
                | "flock"
                | "ionice"
                | "taskset"
                | "chrt"
                | "sandbox-exec"
                | "watch"
                | "strace"
                | "ltrace"
                | "gdb"
                | "lldb"
                | "dtruss"
                | "command"
                | "builtin"
                | "exec"
        )
    };
    let token_is_banned = |tok: &str| -> bool {
        let resolved_target: Option<std::path::PathBuf> = {
            let p = Path::new(tok);
            let candidate = if p.is_absolute() {
                Some(p.to_path_buf())
            } else if p.components().count() > 1 {
                let base_dir = if !cwd.as_os_str().is_empty() {
                    cwd
                } else {
                    project
                };
                Some(base_dir.join(p))
            } else {
                std::env::var_os("PATH").and_then(|pv| {
                    std::env::split_paths(&pv)
                        .map(|d| d.join(tok))
                        .find(|cand| cand.is_file())
                })
            };
            candidate.and_then(|c| std::fs::canonicalize(c).ok())
        };
        let shebang_banned = resolved_target
            .as_deref()
            .and_then(shebang_interpreter)
            .is_some_and(|interp| {
                is_banned_stem(&interp)
                    || std::fs::canonicalize(&interp)
                        .ok()
                        .and_then(|c| c.to_str().map(str::to_string))
                        .is_some_and(|s| is_banned_stem(&s))
            });
        is_banned_stem(tok)
            || resolved_target
                .as_deref()
                .and_then(|c| c.to_str())
                .is_some_and(is_banned_stem)
            || shebang_banned
    };

    for key in ["ref_cmd", "target_cmd"] {
        let matched: Vec<(&str, &Value)> = obj
            .iter()
            .filter(|(k, _)| {
                k.eq_ignore_ascii_case(key) || crate::gates::normalize_tool_name(k) == key
            })
            .map(|(k, v)| (k.as_str(), v))
            .collect();
        if matched.len() > 1 {
            let names: Vec<&str> = matched.iter().map(|(k, _)| *k).collect();
            return Some(format!(
                "bilanx `{key}` specifies duplicate/case-variant keys ({}); refusing ambiguous arguments (fail-closed).",
                names.join(", ")
            ));
        }
        for (_, v) in matched {
            if v.is_null() {
                continue;
            }
            let (tokens, full_cmd): (Vec<String>, String) = match v {
                Value::Str(s) => {
                    let t = s.trim();
                    let toks: Vec<String> = t
                        .split_whitespace()
                        .map(|w| w.trim_matches(|c| matches!(c, '\'' | '"')).to_string())
                        .filter(|w| !w.is_empty())
                        .collect();
                    (toks, t.to_string())
                }
                Value::Array(items) => {
                    if items.iter().any(|it| it.as_str().is_none()) {
                        return Some(format!(
                            "bilanx `{key}` array contains non-string element (fail-closed)."
                        ));
                    }
                    let strs: Vec<String> = items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    let toks: Vec<String> = strs
                        .iter()
                        .map(|s| {
                            s.trim()
                                .trim_matches(|c| matches!(c, '\'' | '"'))
                                .to_string()
                        })
                        .collect();
                    if !toks.is_empty() && toks[0].is_empty() {
                        return Some(format!(
                            "bilanx `{key}` array begins with an empty command token (fail-closed)."
                        ));
                    }
                    let joined = strs
                        .iter()
                        .map(|a| {
                            if a.chars().any(char::is_whitespace) {
                                format!("'{}'", a.replace('\'', "'\\''"))
                            } else {
                                a.clone()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    (toks, joined)
                }
                _ => {
                    return Some(format!(
                        "bilanx `{key}` must be a string or string array (fail-closed)."
                    ));
                }
            };
            if let Some(first_tok) = tokens.first().filter(|s| !s.is_empty()) {
                if token_is_banned(first_tok) {
                    return Some(format!(
                        "bilanx `{key}` cannot execute shell, interpreter, wrapper, script, or admin binary `{first_tok}` over MCP."
                    ));
                }
                if tokens.iter().any(|t| is_exec_wrapper(t)) {
                    for tok in &tokens {
                        if !tok.is_empty() && !tok.starts_with('-') && token_is_banned(tok) {
                            return Some(format!(
                                "bilanx `{key}` cannot execute wrapper or nested shell/interpreter binary `{tok}` over MCP."
                            ));
                        }
                    }
                }
            }
            if !full_cmd.is_empty() {
                if let Some(reason) = crate::protect::shell_command_denial_for(
                    cfg,
                    project,
                    cwd,
                    &full_cmd,
                    harness,
                    is_subagent,
                ) {
                    return Some(reason);
                }
            }
        }
    }
    None
}

fn is_versioned_stem(stem: &str, prefix: &str) -> bool {
    let Some(rest) = stem.strip_prefix(prefix) else {
        return false;
    };
    !rest.is_empty()
        && rest.as_bytes()[0].is_ascii_digit()
        && rest
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b'-')
}

fn shebang_interpreter(path: &Path) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 256];
    let n = file.read(&mut buf).ok()?;
    if n < 2 || &buf[..2] != b"#!" {
        return None;
    }
    let line = std::str::from_utf8(&buf[2..n]).ok()?.lines().next()?.trim();
    let mut parts = line.split_whitespace();
    let first = parts.next()?;
    let first_base = first.rsplit('/').next().unwrap_or(first);
    if first_base.eq_ignore_ascii_case("env") {
        for tok in parts {
            if tok.starts_with('-') || tok.contains('=') {
                continue;
            }
            return Some(tok.to_string());
        }
        return Some("env".to_string());
    }
    Some(first.to_string())
}

pub fn praxis_oracle_cmd_denial(args: &Value) -> Option<String> {
    fn value_has_bespoke_oracle_cmd(v: &Value, depth: usize) -> bool {
        if depth > 6 {
            return false;
        }
        match v {
            Value::Object(pairs) => {
                for (k, val) in pairs {
                    let norm = crate::gates::normalize_tool_name(k);
                    if matches!(norm.as_str(), "oracle_cmd" | "command_probe") {
                        let non_empty = match val {
                            Value::Str(s) => !s.trim().is_empty(),
                            Value::Array(a) => !a.is_empty(),
                            Value::Object(o) => !o.is_empty(),
                            Value::Bool(b) => *b,
                            _ => false,
                        };
                        if non_empty {
                            return true;
                        }
                    }
                    if norm == "kind"
                        && val
                            .as_str()
                            .is_some_and(|s| s.eq_ignore_ascii_case("command_probe"))
                    {
                        return true;
                    }
                    if value_has_bespoke_oracle_cmd(val, depth + 1) {
                        return true;
                    }
                }
                false
            }
            Value::Array(items) => items
                .iter()
                .any(|item| value_has_bespoke_oracle_cmd(item, depth + 1)),
            _ => false,
        }
    }
    if value_has_bespoke_oracle_cmd(args, 0) {
        return Some(
            "praxis_oracle refuses bespoke `command_probe` / `oracle_cmd` execution over MCP; run `praxis oracle` via CLI instead."
                .into(),
        );
    }
    None
}

const MAX_TASK_INPUT_TAIL: usize = 2048;
const MAX_UNFINISHED_TASK_LINE: usize = 4096;
const TASK_INPUT_BOUNDARY_PREFIX: usize = 4096;
const TASK_TAIL_MAX_AGE_SECS: u64 = 2 * 3600;
const TASK_LOCK_STALE_SECS: u64 = 5;

static TASK_LOCK_NONCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct TaskTailLock {
    path: std::path::PathBuf,
    token: String,
}

fn stale_lock_snapshot(
    path: &Path,
    stale_age: Duration,
) -> Option<(String, Option<std::time::SystemTime>)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let mtime = meta.modified().ok();
    let expired = mtime
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age >= stale_age);
    if !expired {
        return None;
    }
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    Some((raw, mtime))
}

impl TaskTailLock {
    fn acquire(tail_path: &Path) -> Result<Self, String> {
        Self::acquire_with(tail_path, Duration::from_secs(TASK_LOCK_STALE_SECS), 100)
    }

    fn acquire_with(
        tail_path: &Path,
        stale_age: Duration,
        max_attempts: usize,
    ) -> Result<Self, String> {
        use std::io::Write;
        if let Some(parent) = tail_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let lock_path = tail_path.with_extension("lock");
        let reap_path = tail_path.with_extension("lock.reap");
        let seq = TASK_LOCK_NONCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let token = format!(
            "pid={}\nnonce={}-{seq}-{nanos}\n",
            std::process::id(),
            mh_core::velum::crypto::id_hex(8)
        );
        for attempt in 0..max_attempts {
            if let Ok(meta) = std::fs::symlink_metadata(&lock_path) {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing symlink task tail lock `{}`",
                        lock_path.display()
                    ));
                }
            }
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(token.as_bytes()).and_then(|_| f.flush()) {
                        let _ = std::fs::remove_file(&lock_path);
                        return Err(format!("failed writing task tail lock: {e}"));
                    }
                    return Ok(Self {
                        path: lock_path,
                        token,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt >= 5 {
                        if let Some((obs_raw, obs_mtime)) =
                            stale_lock_snapshot(&lock_path, stale_age)
                        {
                            match std::fs::OpenOptions::new()
                                .write(true)
                                .create_new(true)
                                .open(&reap_path)
                            {
                                Ok(mut rf) => {
                                    let _ = rf.write_all(token.as_bytes());
                                    drop(rf);
                                    if let Some((cur_raw, cur_mtime)) =
                                        stale_lock_snapshot(&lock_path, stale_age)
                                    {
                                        if cur_raw == obs_raw && cur_mtime == obs_mtime {
                                            let _ = std::fs::remove_file(&lock_path);
                                        }
                                    }
                                    if std::fs::read_to_string(&reap_path).ok().as_deref()
                                        == Some(token.as_str())
                                    {
                                        let _ = std::fs::remove_file(&reap_path);
                                    }
                                    continue;
                                }
                                Err(re) if re.kind() == std::io::ErrorKind::AlreadyExists => {
                                    if stale_lock_snapshot(&reap_path, stale_age).is_some() {
                                        let _ = std::fs::remove_file(&reap_path);
                                    }
                                }
                                Err(_) => {}
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => {
                    return Err(format!("failed acquiring task tail lock: {e}"));
                }
            }
        }
        Err(format!(
            "timed out waiting for task tail lock `{}`",
            lock_path.display()
        ))
    }
}

impl Drop for TaskTailLock {
    fn drop(&mut self) {
        if let Ok(cur) = std::fs::read_to_string(&self.path) {
            if cur == self.token {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

/// Returns `true` when `input` contains TTY control bytes (`0x7f` DEL, any
/// byte `< 0x20` except `\n`, `\t`, or `\r` immediately followed by `\n`) that
/// could edit, erase, or rewrite a terminal line across chunks (including
/// `\x01` Ctrl-A, `\x02`, `\x05`, `\x08` BS, `\x15` Ctrl-U, `\x17` Ctrl-W,
/// `\x1b` ESC, `\x7f` DEL, and bare `\r`).
fn has_tty_line_edit_control_chars(input: &str) -> bool {
    let bytes = input.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0x7f || (b < 0x20 && !matches!(b, b'\n' | b'\t' | b'\r')) {
            return true;
        }
        if b == b'\r' && bytes.get(i + 1) != Some(&b'\n') {
            return true;
        }
    }
    false
}

/// Normalize CRLF and strip TTY control characters (applying BS/DEL/Ctrl-U/Ctrl-W
/// erasure on the current line) so built-in protection scans cannot be split by them.
fn strip_tty_control_chars(input: &str) -> String {
    if !input
        .bytes()
        .any(|b| b == 0x7f || (b < 0x20 && !matches!(b, b'\n' | b'\t')))
    {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x08' | '\x7f' => {
                if !out.ends_with('\n') {
                    out.pop();
                }
            }
            '\x15' => {
                while !out.is_empty() && !out.ends_with('\n') {
                    out.pop();
                }
            }
            '\x17' => {
                while out.ends_with(' ') || out.ends_with('\t') {
                    out.pop();
                }
                while let Some(last) = out.chars().next_back() {
                    if matches!(last, '\n' | ' ' | '\t') {
                        break;
                    }
                    out.pop();
                }
            }
            '\x1b' => {
                // Skip simple ANSI CSI sequence `\x1b[...<letter>`.
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for nc in chars.by_ref() {
                        if nc.is_ascii_alphabetic() || nc == '~' {
                            break;
                        }
                    }
                }
            }
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            other if (other as u32) < 0x20 && !matches!(other, '\n' | '\t') => {}
            other => out.push(other),
        }
    }
    out
}

/// Collapse runs of horizontal whitespace (`' '` / `'\t'`) outside single or
/// double quotes to a single `' '` so whitespace padding cannot evict an
/// unfinished command prefix from the task-input tail or boundary window.
fn collapse_unquoted_horiz_ws(line: &str) -> String {
    let mut out = String::with_capacity(line.len().min(4096));
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_ws = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            }
            out.push(c);
            prev_ws = false;
            continue;
        }
        if in_double {
            if c == '\\' {
                out.push(c);
                if let Some(n) = chars.next() {
                    out.push(n);
                }
                prev_ws = false;
                continue;
            }
            if c == '"' {
                in_double = false;
            }
            out.push(c);
            prev_ws = false;
            continue;
        }
        if c == '\'' {
            in_single = true;
            out.push(c);
            prev_ws = false;
        } else if c == '"' {
            in_double = true;
            out.push(c);
            prev_ws = false;
        } else if c == ' ' || c == '\t' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(c);
            prev_ws = false;
        }
    }
    out
}

/// Bound a single line to at most `max_bytes` while preserving BOTH its
/// command prefix (`head_bytes`) and its trailing bytes.
fn bound_line_head_tail(line: &str, max_bytes: usize, head_bytes: usize) -> String {
    if line.len() <= max_bytes {
        return line.to_string();
    }
    let mut h_end = head_bytes.min(max_bytes.saturating_sub(1)).min(line.len());
    while h_end > 0 && !line.is_char_boundary(h_end) {
        h_end -= 1;
    }
    let tail_budget = max_bytes.saturating_sub(h_end + 1);
    let mut t_start = line.len().saturating_sub(tail_budget);
    while t_start < line.len() && !line.is_char_boundary(t_start) {
        t_start += 1;
    }
    if t_start <= h_end {
        return line.to_string();
    }
    format!("{} {}", &line[..h_end], &line[t_start..])
}

fn unfinished_line_exceeds_limit(prev_tail: &str, input: &str) -> bool {
    let unfinished_raw = if let Some(last_nl) = input.rfind('\n') {
        input[last_nl + 1..].to_string()
    } else {
        let prev_unfinished = match prev_tail.rfind('\n') {
            Some(p) => &prev_tail[p + 1..],
            None => prev_tail,
        };
        format!("{prev_unfinished}{input}")
    };
    collapse_unquoted_horiz_ws(&unfinished_raw).len() > MAX_UNFINISHED_TASK_LINE
}

fn build_task_input_boundary(prev_tail: &str, input: &str) -> String {
    if prev_tail.is_empty() {
        return String::new();
    }
    let first_line_end = input.find('\n').map_or(input.len(), |p| p + 1);
    let first_compacted = collapse_unquoted_horiz_ws(&input[..first_line_end]);
    let first_bounded = bound_line_head_tail(&first_compacted, TASK_INPUT_BOUNDARY_PREFIX, 2048);
    let rest = &input[first_line_end..];
    let room = TASK_INPUT_BOUNDARY_PREFIX.saturating_sub(first_bounded.len());
    let mut rest_end = rest.len().min(room);
    while rest_end > 0 && !rest.is_char_boundary(rest_end) {
        rest_end -= 1;
    }
    format!("{prev_tail}{first_bounded}{}", &rest[..rest_end])
}

fn sweep_stale_task_tails(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten().take(256) {
        let name = ent.file_name();
        let s = name.to_string_lossy();
        if !s.starts_with("task_input_") {
            continue;
        }
        let max_age = if s.ends_with(".tail") {
            TASK_TAIL_MAX_AGE_SECS
        } else if s.ends_with(".lock") || s.ends_with(".reap") {
            60
        } else {
            continue;
        };
        let path = ent.path();
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if !meta.file_type().is_symlink()
                && meta
                    .modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_some_and(|age| age.as_secs() >= max_age)
            {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn raw_task_inputs(tool_input: Option<&Value>) -> Vec<String> {
    let Some(pairs) = tool_input.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, val) in pairs {
        if k.eq_ignore_ascii_case("input") || crate::gates::normalize_tool_name(k) == "input" {
            if let Some(s) = val.as_str() {
                if s.is_empty() {
                    continue;
                }
                if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
                    if let Ok(Value::Str(inner)) = mh_json::parse(s) {
                        if !inner.is_empty() {
                            out.push(inner);
                        }
                        continue;
                    }
                }
                out.push(s.to_string());
            }
        }
    }
    out
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn task_input_tail_path(
    harness: Option<&Path>,
    state: &Path,
    session: &str,
    task_id: &str,
) -> std::path::PathBuf {
    let key = format!("{session}\0{}", task_id.trim().to_ascii_lowercase());
    let hash = fnv1a_64(key.as_bytes());
    let dir = harness.unwrap_or(state);
    dir.join(format!("task_input_{hash:016x}.tail"))
}

fn read_task_input_tail(path: &Path) -> String {
    use std::io::Read;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return String::new();
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return String::new();
    }
    let Ok(file) = std::fs::File::open(path) else {
        return String::new();
    };
    let mut buf = Vec::new();
    if file
        .take(MAX_TASK_INPUT_TAIL as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return String::new();
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn next_task_input_tail(prev_tail: &str, input: &str) -> String {
    if let Some(last_nl) = input.rfind('\n') {
        let unfinished_raw = &input[last_nl + 1..];
        let unfinished_compact = collapse_unquoted_horiz_ws(unfinished_raw);
        let unfinished = bound_line_head_tail(&unfinished_compact, MAX_TASK_INPUT_TAIL, 512);
        if unfinished.len() >= MAX_TASK_INPUT_TAIL {
            return unfinished;
        }
        let room = MAX_TASK_INPUT_TAIL - unfinished.len();
        let completed_input = &input[..=last_nl];
        let completed_tail = if completed_input.len() >= room {
            let mut s = completed_input.len() - room;
            while s < completed_input.len() && !completed_input.is_char_boundary(s) {
                s += 1;
            }
            completed_input[s..].to_string()
        } else {
            let need = room - completed_input.len();
            let mut s = prev_tail.len().saturating_sub(need);
            while s < prev_tail.len() && !prev_tail.is_char_boundary(s) {
                s += 1;
            }
            format!("{}{}", &prev_tail[s..], completed_input)
        };
        return format!("{completed_tail}{unfinished}");
    }
    let (prev_completed, prev_unfinished) = match prev_tail.rfind('\n') {
        Some(p) => (&prev_tail[..=p], &prev_tail[p + 1..]),
        None => ("", prev_tail),
    };
    let combined_unfinished = format!("{prev_unfinished}{input}");
    let unfinished_compact = collapse_unquoted_horiz_ws(&combined_unfinished);
    let unfinished = bound_line_head_tail(&unfinished_compact, MAX_TASK_INPUT_TAIL, 512);
    if unfinished.len() >= MAX_TASK_INPUT_TAIL || prev_completed.is_empty() {
        return unfinished;
    }
    let room = MAX_TASK_INPUT_TAIL - unfinished.len();
    let mut s = prev_completed.len().saturating_sub(room);
    while s < prev_completed.len() && !prev_completed.is_char_boundary(s) {
        s += 1;
    }
    format!("{}{unfinished}", &prev_completed[s..])
}

fn write_task_input_tail_raw(path: &Path, tail: &str) {
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return;
        }
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, tail.as_bytes());
}

fn task_input_sensitive_ref_denial(
    input: &str,
    combined: &str,
    protections_active: bool,
) -> Option<String> {
    let _ = protections_active;
    const BUILTIN_MARKERS: &[&str] = &[
        ".sigillum",
        "spec-lock.manifest",
        "allowed_signers",
        "_harness/gate",
    ];
    for text in [input, combined] {
        let norm = text.to_ascii_lowercase().replace('\\', "/");
        for marker in BUILTIN_MARKERS {
            if norm.contains(marker) {
                return Some(format!(
                    "manage_task send_input referencing protected path `{marker}` is blocked by built-in protection."
                ));
            }
        }
    }
    None
}
