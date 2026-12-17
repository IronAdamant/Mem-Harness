//! Reviewer gate dispatch, Chisel verification contract caching, and shell-gate guards.
//!
//! The reviewer gate is scoped per diff (`worktree`, `base`, `head`) via
//! [`crate::verdict`]: only added suppressions in `chisel_diff_impact` turn a
//! diff's verdict red, and only a reviewer started on that diff is stopped.
//! Dead gates that could not fire on Claude Code (`DISPOSED`, `write_set`, and
//! the old global `.mechanical-gates.json` file) have been removed.

use crate::brief::Runner;
use crate::verdict::{self, Ctx, Outcome};
use mh_core::contract::VerificationContract;
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Tool names used by hosts to dispatch or message subagents.
pub const DISPATCH_TOOLS: &[&str] = &[
    "Agent",
    "Task",
    "invoke_subagent",
    "dispatch_subagent",
    "swarm",
    "SendMessage",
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

const PROJECT_CONTRACT_FILE: &str = ".swarmwork/verification_contract.json";
const HARNESS_CONTRACT_FILE: &str = "verification_contract.json";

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
                    | "timeout"
                    | "timed_out"
                    | "timedout"
                    | "crashed"
                    | "aborted"
                    | "max_turns"
                    | "tool_error"
                    | "killed"
            ) {
                return Some(format!("{key}={raw}"));
            }
        }
    }
    None
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn unquote_json_str(s: &str) -> String {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        if let Ok(Value::Str(inner)) = mh_json::parse(t) {
            return inner;
        }
    }
    t.to_string()
}

fn bare_tool_name(name: &str) -> &str {
    let n = name.trim();
    let n = n.rsplit("__").next().unwrap_or(n);
    let n = n.rsplit(':').next().unwrap_or(n);
    n.strip_prefix("mcp_mem-harness_")
        .or_else(|| n.strip_prefix("mcp_mem_harness_"))
        .unwrap_or(n)
}

fn parse_maybe_json(v: &Value) -> Value {
    if let Some(s) = v.as_str() {
        if let Ok(parsed) = mh_json::parse(s.trim()) {
            if let Some(s2) = parsed.as_str() {
                if let Ok(parsed2) = mh_json::parse(s2.trim()) {
                    return parsed2;
                }
            }
            return parsed;
        }
    }
    v.clone()
}

/// Unwrap wrapper tool calls (`harness_call`, `call_mcp_tool`) to `(bare_name, inner_args)`.
pub fn unwrap_tool_call(v: &Value) -> (String, Option<Value>) {
    let mut name = v
        .get("tool_name")
        .or_else(|| v.get("toolCall").and_then(|tc| tc.get("name")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut input = v
        .get("tool_input")
        .or_else(|| v.get("toolCall").and_then(|tc| tc.get("args")))
        .map(parse_maybe_json);

    for _ in 0..3 {
        let bare = bare_tool_name(&name).to_string();
        let keys: &[&str] = match bare.as_str() {
            "harness_call" => &["tool", "ToolName", "tool_name", "name"],
            "call_mcp_tool" => &["ToolName", "tool_name", "tool", "name"],
            _ => return (bare, input),
        };
        let Some(obj) = input.as_ref().filter(|i| i.as_object().is_some()) else {
            return (bare, input);
        };
        let inner_name = keys
            .iter()
            .find_map(|k| obj.get(k).and_then(Value::as_str))
            .map(unquote_json_str)
            .filter(|s| !s.is_empty());
        let Some(next_name) = inner_name else {
            return (bare, input);
        };
        let next_input = ["arguments", "Arguments", "args"]
            .iter()
            .find_map(|k| obj.get(k))
            .filter(|val| !val.is_null())
            .map(parse_maybe_json);
        name = next_name;
        input = next_input;
    }
    (bare_tool_name(&name).to_string(), input)
}

fn extract_vc(p: &Value) -> Option<VerificationContract> {
    let body = p
        .get("result")
        .filter(|r| r.as_object().is_some())
        .unwrap_or(p);
    p.get("verification_contract")
        .or_else(|| body.get("verification_contract"))
        .and_then(VerificationContract::from_value)
}

/// Observe a proxied MCP reply in `mh-proxy`: caches any Chisel verification
/// contract and records a per-diff verdict for `chisel_diff_impact`.
pub fn observe_proxy_result(
    project: Option<&Path>,
    harness: Option<&Path>,
    tool: &str,
    args: Option<&Value>,
    is_err: bool,
    payload: Option<&Value>,
) {
    let bare = bare_tool_name(tool);
    if is_err || bare != "chisel_diff_impact" {
        return;
    }
    let Some(p) = payload else { return };
    if let Some(h) = harness {
        if let Some(vc) = extract_vc(p) {
            save_verification_contract(h, &vc);
        }
    }
    if let Some(proj) = project {
        let ctx = Ctx {
            project: proj,
            harness,
            run: &crate::run_command,
            now: now_secs(),
        };
        let _ = verdict::record_answer(&ctx, args, p);
    }
}

/// Observe a `PostToolUse` payload for `chisel_diff_impact` (direct or wrapped).
pub fn observe_post_tool(
    project: &Path,
    harness: Option<&Path>,
    v: &Value,
    now: u64,
    run: &Runner,
) {
    let (bare, inner_input) = unwrap_tool_call(v);
    if bare != "chisel_diff_impact" {
        return;
    }
    let resp = v.get("tool_response").or_else(|| v.get("tool_result"));
    let is_err = v.get("is_error").and_then(Value::as_bool) == Some(true)
        || v.get("isError").and_then(Value::as_bool) == Some(true)
        || resp
            .and_then(|r| r.get("isError").or_else(|| r.get("is_error")))
            .and_then(Value::as_bool)
            == Some(true);
    if is_err {
        return;
    }
    let payload = resp.and_then(|r| {
        if let Some(sc) = r
            .get("structuredContent")
            .filter(|v| v.as_object().is_some())
        {
            Some(sc.clone())
        } else if r.as_object().is_some() && r.get("content").is_none() {
            Some(r.clone())
        } else if let Some(s) = r.as_str() {
            mh_json::parse(s.trim()).ok()
        } else {
            r.get("content")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .and_then(|s| mh_json::parse(s.trim()).ok())
        }
    });
    let Some(p) = payload else { return };
    if let Some(h) = harness {
        if let Some(vc) = extract_vc(&p) {
            save_verification_contract(h, &vc);
        }
    }
    let ctx = Ctx {
        project,
        harness,
        run,
        now,
    };
    let _ = verdict::record_answer(&ctx, inner_input.as_ref(), &p);
}

/// Whether `agent_type` is a critic/reviewer role subject to the per-diff reviewer gate.
pub fn is_critic_role(cfg: &Config, agent_type: &str) -> bool {
    matches!(
        cfg.templates.role_for(agent_type),
        Some("critic" | "reviewer" | "review")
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
    if !DISPATCH_TOOLS.contains(&tool) {
        return None;
    }
    let input = v.get("tool_input")?;
    let swarm_action = (tool == "swarm").then(|| {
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

/// Detect a shell command attempting to invoke `mem-harness gate waive` (or
/// `gate waive`), which only a person in a terminal may run.
pub fn is_shell_gate_waive(cmd: &str) -> bool {
    let tokens: Vec<String> = cmd
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        .map(|t| t.trim_matches(|c: char| matches!(c, '"' | '\'' | '`')))
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect();
    tokens.windows(2).any(|w| w[0] == "gate" && w[1] == "waive")
}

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

/// Load a shared Chisel `verification_contract` from inline payload, project, or harness dir.
pub fn load_verification_contract(
    project: &Path,
    harness: Option<&Path>,
    inline: Option<&Value>,
) -> Option<VerificationContract> {
    if let Some(v) = inline {
        if let Some(vc) = v
            .get("verification_contract")
            .or_else(|| v.get("verificationContract"))
            .and_then(VerificationContract::from_value)
        {
            return Some(vc);
        }
    }
    let mut candidates = vec![project.join(PROJECT_CONTRACT_FILE)];
    if let Some(h) = harness {
        candidates.push(h.join(HARNESS_CONTRACT_FILE));
    }
    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(v) = mh_json::parse(text.trim()) {
                if let Some(vc) = VerificationContract::from_value(&v) {
                    return Some(vc);
                }
            }
        }
    }
    None
}

/// Save a shared `verification_contract` to `<harness>/verification_contract.json`.
pub fn save_verification_contract(harness: &Path, vc: &VerificationContract) {
    if std::fs::create_dir_all(harness).is_ok() {
        let _ = std::fs::write(
            harness.join(HARNESS_CONTRACT_FILE),
            vc.to_value().to_json() + "\n",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_gate_waive_is_detected() {
        assert!(is_shell_gate_waive(
            "mem-harness gate waive --worktree /a --base a --head b --reason ok"
        ));
        assert!(is_shell_gate_waive(
            r#""C:\Users\me\.cargo\bin\mem-harness.exe" 'gate' "waive" --reason x"#
        ));
        assert!(is_shell_gate_waive("echo hi && mem-harness gate waive"));
        assert!(!is_shell_gate_waive("mem-harness gate status"));
        assert!(!is_shell_gate_waive("cargo test"));
    }

    #[test]
    fn protected_scope_check_flags_only_protected_files() {
        let mut cfg = Config::builtin();
        cfg.brief.protected = vec!["ci/gate/*.toml".into()];
        let mutated = vec![
            "src/parser/frame.rs".to_string(),
            "ci/gate/policy.toml".to_string(),
        ];
        let prot = check_protected_scope(&cfg, &mutated);
        assert_eq!(prot.len(), 1);
        assert!(prot[0].contains("ci/gate/policy.toml"));
    }
}
