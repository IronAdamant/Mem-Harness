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
pub const GATE_MATCHER: &str = "Write|Edit|MultiEdit|NotebookEdit|Bash|Agent|Task|SendMessage|mcp__mem-harness__harness_measure|mcp__mem-harness__harness_call|mcp__mem-harness__legatus_.*|mcp__mem-harness__bilanx_run|mcp__mem-harness__bilanx_replay|mcp__mem-harness__praxis_oracle|delete_file|remove_file|move_file|rename_file|copy_file|apply_patch";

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
    if matches!(unwrapped_bare.as_str(), "bilanx_run" | "bilanx_replay") {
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

fn bilanx_cmd_denial(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    args: &Value,
    harness: Option<&Path>,
    is_subagent: bool,
) -> Option<String> {
    let obj = args.as_object()?;
    for key in ["ref_cmd", "target_cmd"] {
        let val = obj
            .iter()
            .find(|(k, _)| {
                k.eq_ignore_ascii_case(key) || crate::gates::normalize_tool_name(k) == key
            })
            .map(|(_, v)| v);
        let Some(v) = val else { continue };
        let (first_tok, full_cmd): (String, String) = match v {
            Value::Str(s) => {
                let t = s.trim();
                let first = t.split_whitespace().next().unwrap_or("").to_string();
                (first, t.to_string())
            }
            Value::Array(items) => {
                let strs: Vec<String> = items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let first = strs.first().cloned().unwrap_or_default();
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
                (first, joined)
            }
            _ => continue,
        };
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
                    | "xargs"
                    | "script"
                    | "arch"
                    | "nice"
                    | "nohup"
                    | "caffeinate"
                    | "xcrun"
                    | "timeout"
                    | "make"
                    | "open"
                    | "launchctl"
                    | "rm"
                    | "rmdir"
                    | "mv"
                    | "cp"
                    | "dd"
                    | "ln"
                    | "unlink"
                    | "chmod"
                    | "chown"
                    | "curl"
                    | "wget"
                    | "ditto"
                    | "tar"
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
        let resolved_target: Option<std::path::PathBuf> = {
            let p = Path::new(&first_tok);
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
                        .map(|d| d.join(&first_tok))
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
        if is_banned_stem(&first_tok)
            || resolved_target
                .as_deref()
                .and_then(|c| c.to_str())
                .is_some_and(is_banned_stem)
            || shebang_banned
        {
            return Some(format!(
                "bilanx `{key}` cannot execute shell, interpreter, script, or admin binary `{first_tok}` over MCP."
            ));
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

fn praxis_oracle_cmd_denial(args: &Value) -> Option<String> {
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
