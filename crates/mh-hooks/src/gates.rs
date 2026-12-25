//! Reviewer gate dispatch, Chisel verification contract caching, and shell-gate guards.
//!
//! The reviewer gate is scoped per diff (`worktree`, `base`, `head`) via
//! [`crate::verdict`]: only added suppressions in `chisel_diff_impact` turn a
//! diff's verdict red, and only a reviewer started on that diff is stopped.
//! Dead gates that could not fire on Claude Code (`DISPOSED`, `write_set`, and
//! the old global `.mechanical-gates.json` file) have been removed.

use crate::brief::Runner;
use crate::verdict::{self, Ctx, Outcome};
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};

pub(crate) use crate::gates_chisel::unquote_json_str;
pub use crate::gates_chisel::{
    load_verification_contract, observe_post_tool, observe_proxy_result,
    save_verification_contract, unwrap_tool_call, unwrap_tool_call_checked,
};

/// Tool names used by hosts to dispatch or message subagents.
pub const DISPATCH_TOOLS: &[&str] = &[
    "Agent",
    "Task",
    "invoke_subagent",
    "dispatch_subagent",
    "swarm",
    "SendMessage",
    "send_message",
];

/// Shell tool names whose `command` / `cmd` input PreToolUse checks for
/// `mem-harness gate waive` and writes to protected system paths.
pub const SHELL_TOOLS: &[&str] = &[
    "Bash",
    "run_command",
    "Shell",
    "PowerShell",
    "Execute",
    "shell",
    "bash",
];

/// Convert camelCase / PascalCase / kebab-case tool and parameter names to
/// canonical lowercase snake_case (`ApplyPatch` -> `apply_patch`,
/// `write-file` -> `write_file`, `HarnessCall` -> `harness_call`,
/// `legatus-dispatch` -> `legatus_dispatch`, `file-path` -> `file_path`,
/// `C2-RT-7`, `MR2-L-2`, `MR2-L-3`).
pub fn normalize_tool_name(name: &str) -> String {
    mh_core::host_profile::normalize_tool_key(name)
}

/// Strictly parse `args` / `tool_input` into a JSON object (`C2-CB-4`):
/// - absent (`None`) -> empty object `{}`
/// - `Value::Object` -> cloned as-is
/// - `Value::Str` -> parsed as JSON (up to 2 stringified layers) requiring a JSON object
/// - anything else (`Array`, `Null`, `Bool`, `Num`, malformed/non-object string) -> `Err`
pub fn parse_tool_args_object(raw: Option<&Value>) -> Result<Value, &'static str> {
    match raw {
        None => Ok(Value::obj(vec![])),
        Some(v @ Value::Object(_)) => Ok(v.clone()),
        Some(Value::Str(s)) => {
            let first = mh_json::parse(s.trim())
                .map_err(|_| "stringified tool arguments is not valid JSON")?;
            match first {
                v @ Value::Object(_) => Ok(v),
                Value::Str(inner) => match mh_json::parse(inner.trim()) {
                    Ok(v @ Value::Object(_)) => Ok(v),
                    _ => Err("stringified tool arguments must decode to a JSON object"),
                },
                _ => Err("stringified tool arguments must decode to a JSON object"),
            }
        }
        Some(_) => Err("tool arguments must be a JSON object (or stringified JSON object)"),
    }
}

/// Case-insensitive + camelCase/snake_case check for subagent dispatch/message tools (`MH2-3`, `C2-RT-7`).
pub fn is_dispatch_tool(name: &str) -> bool {
    let n = name.trim();
    let norm = normalize_tool_name(n);
    DISPATCH_TOOLS
        .iter()
        .any(|t| t.eq_ignore_ascii_case(n) || normalize_tool_name(t) == norm)
}

/// Case-insensitive + camelCase/snake_case check for shell execution tools (`MH2-3`, `C2-RT-7`).
pub fn is_shell_tool(name: &str) -> bool {
    let n = name.trim();
    let norm = normalize_tool_name(n);
    SHELL_TOOLS
        .iter()
        .any(|t| t.eq_ignore_ascii_case(n) || normalize_tool_name(t) == norm)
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

/// Path storing a subagent's pre-run per-file protected-scope baseline inside `state`.
pub fn scope_baseline_file(state: &Path, session: &str, agent_id: &str) -> PathBuf {
    let key = if agent_id.trim().is_empty() {
        "subagent"
    } else {
        agent_id.trim()
    };
    crate::quiet::session_dir(state, session_key(session))
        .join(format!("{}.scope-snap", clean(key)))
}

/// Path recording the files a subagent's own PostToolUse tool calls wrote.
pub fn agent_writes_file(state: &Path, session: &str, agent_id: &str) -> PathBuf {
    let key = if agent_id.trim().is_empty() {
        "subagent"
    } else {
        agent_id.trim()
    };
    crate::quiet::session_dir(state, session_key(session)).join(format!("{}.writes", clean(key)))
}

/// Returns a concise failure/timeout reason when a stop payload indicates
/// an abnormal end (used for Praxis abnormal-termination ingest).
pub fn failed_stop_reason(v: &Value) -> Option<String> {
    if v.get("failed").and_then(Value::as_bool) == Some(true) {
        return Some("failed=true".into());
    }
    if v.get("timed_out").and_then(Value::as_bool) == Some(true)
        || v.get("timedOut").and_then(Value::as_bool) == Some(true)
    {
        return Some("timed_out=true".into());
    }
    if let Some(code) = v
        .get("exit_code")
        .or_else(|| v.get("exitCode"))
        .and_then(Value::as_i64)
    {
        if code != 0 {
            return Some(format!("exit_code={code}"));
        }
    }
    for key in [
        "termination_reason",
        "terminationReason",
        "stop_reason",
        "stopReason",
        "status",
    ] {
        if let Some(raw) = v.get(key).and_then(Value::as_str).map(str::trim) {
            if matches!(
                raw.to_ascii_lowercase().as_str(),
                "failed"
                    | "fail"
                    | "error"
                    | "internal_error"
                    | "timeout"
                    | "timed_out"
                    | "timedout"
                    | "crashed"
                    | "aborted"
                    | "cancelled"
                    | "canceled"
                    | "max_turns"
                    | "max_invocations"
                    | "max_steps"
                    | "max_tokens"
                    | "context_limit"
                    | "rate_limited"
                    | "quota_exceeded"
                    | "interrupted"
                    | "terminated"
                    | "tool_error"
                    | "killed"
                    | "fatal"
                    | "exception"
                    | "panic"
            ) {
                return Some(format!("{key}={raw}"));
            }
        }
    }
    None
}

/// Whether `agent_type` is a critic/reviewer/council role subject to the per-diff reviewer gate.
pub fn is_critic_role(cfg: &Config, agent_type: &str) -> bool {
    matches!(
        cfg.templates.role_for(agent_type),
        Some(
            "critic"
                | "reviewer"
                | "review"
                | "verify_tracer"
                | "verify_breaker"
                | "verify_simplifier"
        )
    )
}

fn dispatch_prompt_text(input: &Value) -> String {
    let mut parts = Vec::new();
    for key in ["prompt", "brief", "description", "message", "task"] {
        if let Some(s) = input.get(key).and_then(Value::as_str) {
            let t = s.trim();
            if !t.is_empty() {
                parts.push(t);
            }
        }
    }
    parts.join("\n")
}

fn red_block_message(v: &verdict::Verdict) -> String {
    format!(
        "Reviewer gate RED for {}: {}. Fix or give a reason and commit (a new head clears this verdict), or ask a person to waive it in a terminal with `{}`.",
        v.diff.label(),
        v.evidence(),
        verdict::waive_command(&v.diff)
    )
}

fn check_verdict_text(
    cfg: &Config,
    project: &Path,
    harness: Option<&Path>,
    v: &Value,
    text: &str,
    now: u64,
    run: &Runner,
) -> Option<verdict::Verdict> {
    if text.trim().is_empty() {
        return None;
    }
    let cwd = v
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    let ctx = Ctx {
        project,
        harness,
        run,
        now,
    };
    match verdict::for_reviewer(&ctx, cfg, text, cwd) {
        Outcome::Red(red) => Some(red),
        Outcome::NoDiff | Outcome::NoVerdict(_) | Outcome::Green(_) | Outcome::Waived(_) => None,
    }
}

/// `PreToolUse` check for subagent dispatch tools: blocks dispatching a
/// critic/reviewer ONLY when the diff named in its prompt has a standing red
/// verdict (and no waiver).
pub fn check_dispatch_gate_in(
    cfg: &Config,
    project: &Path,
    harness: Option<&Path>,
    v: &Value,
    now: u64,
    run: &Runner,
) -> Option<String> {
    let tool = v.get("tool_name").and_then(Value::as_str).unwrap_or("");
    if !is_dispatch_tool(tool) {
        return None;
    }
    // Zero-Reuse Failed-Agent Ratchet (Surfaces 1 & 2) + Gen 3 / surgical round caps.
    if let Some(reason) = crate::reuse::check_dispatch_resume(cfg, harness, v) {
        return Some(reason);
    }
    let input = v.get("tool_input")?;
    let swarm_action = tool.trim().eq_ignore_ascii_case("swarm").then(|| {
        input
            .get("action")
            .and_then(Value::as_str)
            .map(|s| unquote_json_str(s).to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    });
    if let Some(Some(act)) = swarm_action {
        if act != "add" {
            return None;
        }
    }
    let role_hint = ["subagent_type", "agent_type", "agentType", "role", "name"]
        .iter()
        .find_map(|k| input.get(k).and_then(Value::as_str))
        .map(unquote_json_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    if role_hint.is_empty() || !is_critic_role(cfg, &role_hint) {
        return None;
    }
    let prompt = dispatch_prompt_text(input);
    check_verdict_text(cfg, project, harness, v, &prompt, now, run)
        .map(|red| red_block_message(&red))
}

/// `SubagentStart` check for a critic/reviewer subagent: inspects prompt /
/// description from hook input or `agent-<id>.meta.json` and stops only when
/// that named diff has a standing red verdict.
pub fn check_reviewer_start(
    cfg: &Config,
    project: &Path,
    harness: Option<&Path>,
    v: &Value,
    kind: &str,
    now: u64,
    run: &Runner,
) -> Option<String> {
    if !is_critic_role(cfg, kind) {
        return None;
    }
    let mut parts: Vec<String> = ["prompt", "brief", "description", "task"]
        .iter()
        .filter_map(|k| v.get(k).and_then(Value::as_str).map(str::trim))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    if let Some(meta) = crate::context::record_of(v).map(|r| r.with_extension("meta.json")) {
        if let Some(mv) = std::fs::read_to_string(meta)
            .ok()
            .and_then(|raw| mh_json::parse(raw.trim()).ok())
        {
            parts.extend(
                ["prompt", "description"]
                    .iter()
                    .filter_map(|k| mv.get(k).and_then(Value::as_str).map(str::trim))
                    .filter(|t| !t.is_empty())
                    .map(str::to_string),
            );
        }
    }
    check_verdict_text(cfg, project, harness, v, &parts.join("\n"), now, run).map(|red| {
        format!(
            "STOP ({}). Do not review this diff until it is cleared.",
            red_block_message(&red)
        )
    })
}

pub use crate::protect::is_shell_gate_waive;

/// Check `mutated` project-relative paths against `cfg.brief.protected`.
pub fn check_protected_scope(cfg: &Config, mutated: &[String]) -> Vec<String> {
    let mut hits = Vec::new();
    for raw in mutated {
        let rel = mh_core::config::normalize_match_path(raw.trim());
        if rel.is_empty() {
            continue;
        }
        if let Some(pat) = cfg
            .brief
            .protected
            .iter()
            .find(|pat| mh_core::config::path_matches(pat, &rel))
        {
            hits.push(format!("{rel} (matches brief.protected `{pat}`)"));
        }
    }
    hits
}
