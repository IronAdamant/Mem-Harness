//! Antigravity (AGY) hook protocol and transcript adapters.
//!
//! Translates AGY camelCase protojson hook payloads to and from the core
//! [`crate::hook`] events, persists deferred messages via append-only JSONL
//! ([`agy_queue`]), and parses AGY `transcript.jsonl` records ([`agy_transcript`]).

#[path = "agy_queue.rs"]
mod agy_queue;
#[path = "agy_tools.rs"]
mod agy_tools;
#[path = "agy_transcript.rs"]
mod agy_transcript;
#[cfg(test)]
#[path = "agy_tests.rs"]
mod tests;

pub use agy_tools::has_agy_signature_bytes;
pub use agy_transcript::{parse_agy_turn_line, parse_agy_usage};

use crate::hook::{self, Deps};
use agy_queue::drain_queue;
use agy_tools::{run_agy_post_tool, run_agy_pre_tool};
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};

/// PreToolUse matcher for AGY file-editing tools, deletion/patch tools, shell/workflow/task
/// commands (`run_command`, `run_workflow`, `manage_task`), and
/// `harness_measure`/`harness_call`/`legatus_*`/`bilanx_*` wrappers.
pub const AGY_GATE_MATCHER: &str = "write_file|edit_file|write_to_file|replace_file_content|multi_replace_file_content|delete_file|remove_file|move_file|rename_file|copy_file|apply_patch|run_command|run_workflow|manage_task|.*harness_measure|.*harness_call|.*harness_verify_diff|.*legatus_.*|.*bilanx_(run|replay)|.*praxis_oracle|call_mcp_tool";

/// PreToolUse matcher for AGY subagent dispatch/message tools (omits Claude-only `Task`, `C1-E2E-7`).
pub const AGY_DISPATCH_MATCHER: &str =
    "invoke_subagent|dispatch_subagent|swarm|Agent|SendMessage|send_message";

/// PostToolUse matcher for AGY file-editing tools, `run_command`, and MCP gates.
pub const AGY_POST_TOOL_MATCHER: &str = "write_file|edit_file|write_to_file|replace_file_content|multi_replace_file_content|delete_file|remove_file|apply_patch|run_command|.*(trammel_verify_step|chisel_record_result|chisel_diff_impact|chisel_runner_gate|wikifier_record_changes?|harness_call|call_mcp_tool)";

/// Returns true when `stdin` looks like an AGY camelCase hook JSON payload
/// (also detects truncated/over-depth AGY payloads via depth-1 JSON key scanning
/// so `--host auto pre-tool` fails closed in AGY format without false-positiving
/// on nested keys inside Claude payloads, `C1-CB-1`, `C2-RT-9`).
pub fn is_agy_payload(stdin: &str) -> bool {
    let trimmed = stdin.trim();
    if let Ok(v) = mh_json::parse(trimmed) {
        return v.get("hookEventName").is_some()
            || v.get("conversationId").is_some()
            || v.get("toolCall").is_some()
            || v.get("invocationNum").is_some()
            || v.get("terminationReason").is_some()
            || v.get("subagentId").is_some()
            || v.get("subagentType").is_some()
            || v.get("compactSummary").is_some()
            || v.get("agentTranscriptPath").is_some()
            || v.get("continuationActive").is_some();
    }
    has_agy_signature_bytes(trimmed.as_bytes())
}

/// Extracts the workspace/project directory from an AGY hook stdin payload.
pub fn project_root_from_stdin(stdin: &str) -> Option<PathBuf> {
    let v = mh_json::parse(stdin.trim()).ok()?;
    let allow_home = v
        .get("allowHomeRoot")
        .or_else(|| v.get("allow_home_root"))
        .and_then(Value::as_bool)
        .unwrap_or_else(mh_core::project::allow_home_root_env);
    let cwd = v
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let workspaces: Vec<PathBuf> = v
        .get("workspacePaths")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    if cwd.is_none() && workspaces.is_empty() {
        return None;
    }
    mh_core::project::select_project_root(cwd.as_deref(), &workspaces, allow_home).ok()
}

pub(super) fn extract_additional_context(reply: &str) -> Option<String> {
    let v = mh_json::parse(reply.trim()).ok()?;
    let nested = v
        .get("hookSpecificOutput")
        .and_then(|h| h.get("additionalContext"))
        .and_then(Value::as_str);
    let top = v.get("additionalContext").and_then(Value::as_str);
    nested
        .or(top)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn inject_system_message(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return "{}".to_string();
    }
    Value::obj(vec![(
        "injectSteps",
        Value::Array(vec![Value::obj(vec![(
            "systemMessage",
            Value::obj(vec![("systemMessage", Value::str(text))]),
        )])]),
    )])
    .to_json()
}

pub(super) fn allow_decision() -> String {
    Value::obj(vec![("decision", Value::str("allow"))]).to_json()
}

pub(super) fn deny_decision(reason: &str) -> String {
    Value::obj(vec![
        ("decision", Value::str("deny")),
        ("reason", Value::str(reason)),
    ])
    .to_json()
}

fn field_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

pub(super) fn base_claude_stdin(v: &Value, project: &Path) -> Vec<(&'static str, Value)> {
    let cwd = field_str(v, "cwd");
    let cwd = if cwd.is_empty() {
        project.to_string_lossy().into_owned()
    } else {
        cwd.to_string()
    };
    let mut fields = vec![
        ("session_id", Value::str(field_str(v, "conversationId"))),
        ("cwd", Value::str(cwd)),
        ("host", Value::str("agy")),
    ];
    let model = ["modelId", "model_id", "model"]
        .iter()
        .map(|k| field_str(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    if !model.is_empty() {
        fields.push(("model_id", Value::str(model)));
    }
    let transcript = field_str(v, "transcriptPath");
    if !transcript.is_empty() {
        fields.push(("transcript_path", Value::str(transcript)));
    }
    let conv_id = field_str(v, "conversationId");
    let root_conv_id = ["rootConversationId", "root_conversation_id"]
        .iter()
        .map(|k| field_str(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let agent_id = ["agentId", "subagentId", "agent_id"]
        .iter()
        .map(|k| field_str(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    if !agent_id.is_empty() {
        fields.push(("agent_id", Value::str(agent_id)));
    } else if !conv_id.is_empty()
        && !root_conv_id.is_empty()
        && !conv_id.eq_ignore_ascii_case(root_conv_id)
    {
        fields.push(("agent_id", Value::str(conv_id)));
    }
    let agent_type = ["agentType", "subagentType", "agent_type"]
        .iter()
        .map(|k| field_str(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    if !agent_type.is_empty() {
        fields.push(("agent_type", Value::str(agent_type)));
    }
    fields
}

pub(super) fn copy_opt_field(
    v: &Value,
    src_keys: &[&str],
    dst: &'static str,
    fields: &mut Vec<(&'static str, Value)>,
) {
    for k in src_keys {
        if let Some(val) = v.get(k) {
            if !val.is_null() {
                fields.push((dst, val.clone()));
                return;
            }
        }
    }
}

fn agy_stop_reply(out: &str) -> String {
    let Ok(res) = mh_json::parse(out.trim()) else {
        return allow_decision();
    };
    if res.get("decision").and_then(Value::as_str) == Some("block") {
        let why = res
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("Mem-Harness requested a follow-up before stopping.");
        return Value::obj(vec![
            ("decision", Value::str("continue")),
            ("reason", Value::str(why)),
        ])
        .to_json();
    }
    allow_decision()
}

/// Handle one AGY hook event and return strict AGY protojson for stdout.
pub fn run_agy_hook(
    cfg: &Config,
    project: &Path,
    event: &str,
    stdin: &str,
) -> Result<String, String> {
    let harness = mh_core::inbox::harness_dir(project);
    run_agy_hook_with_harness(cfg, project, harness, event, stdin)
}

/// Handle one AGY hook event with an explicit optional harness dir (used when
/// evaluating `pre-tool` fail-closed from `$HOME` with `harness: None`, `MH2-1`).
pub fn run_agy_hook_with_harness(
    cfg: &Config,
    project: &Path,
    harness: Option<PathBuf>,
    event: &str,
    stdin: &str,
) -> Result<String, String> {
    let ready = |c: &Config, p: &Path| crate::ready::check(c, p);
    let feed = |input: &str, cwd: &Path, timeout: std::time::Duration| {
        crate::run::run_command_input("libellus", &["spend", "--stdin"], cwd, timeout, input)
    };
    let deps = Deps {
        run: &crate::run_command,
        ready: &ready,
        harness,
        state: std::env::temp_dir().join("mem-harness"),
        feed: &feed,
        now: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    run_agy_hook_inner(
        cfg,
        project,
        event,
        stdin,
        &deps,
        Some(&crate::run::run_command_env),
    )
}

/// [`run_agy_hook`] with external dependencies injected for unit tests.
pub fn run_agy_hook_with(
    cfg: &Config,
    project: &Path,
    event: &str,
    stdin: &str,
    deps: &Deps,
) -> Result<String, String> {
    run_agy_hook_inner(cfg, project, event, stdin, deps, None)
}

fn forward_to_vigil(cfg: &Config, project: &Path, event: &str, stdin: &str) {
    let Some(spec) = cfg.backend("vigil") else {
        return;
    };
    if mh_core::project::is_refused_root(project) {
        return;
    }
    let cli = spec
        .ready
        .as_ref()
        .and_then(|r| r.command.first())
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("vigil");
    if mh_core::project::find_command(cli, project).is_none() {
        return;
    }
    let vigil_event = match event {
        "session-start" => "session-start",
        "stop" => "stop",
        "subagent-start" => "subagent-start",
        "subagent-stop" => "subagent-stop",
        _ => return,
    };
    let _ = crate::run::run_command_input(
        cli,
        &["hook", "--host", "agy", vigil_event],
        project,
        std::time::Duration::from_secs(3),
        stdin,
    );
}

fn run_agy_hook_inner(
    cfg: &Config,
    project: &Path,
    event: &str,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> Result<String, String> {
    let parsed = mh_json::parse(stdin.trim());
    // C1-CB-1: PreToolUse MUST NEVER fail open on unparseable, truncated, or
    // over-depth (>256) JSON stdin — return explicit AGY `deny` immediately!
    if event == "pre-tool" {
        match &parsed {
            Ok(val) if val.as_object().is_some() => {}
            Ok(_) => {
                return Ok(deny_decision(
                    "PreToolUse hook refused non-object JSON payload (fail-closed).",
                ));
            }
            Err(e) => {
                return Ok(deny_decision(&format!(
                    "PreToolUse hook refused malformed, truncated, or over-depth JSON payload (fail-closed): {e}"
                )));
            }
        }
    }
    let v = parsed.unwrap_or_else(|_| Value::obj(vec![]));
    let session = field_str(&v, "conversationId");
    if praxis_run.is_some()
        && matches!(
            event,
            "session-start" | "stop" | "subagent-start" | "subagent-stop"
        )
    {
        forward_to_vigil(cfg, project, event, stdin);
    }

    match event {
        "session-start" => {
            let mut fields = base_claude_stdin(&v, project);
            fields.push(("source", Value::str("startup")));
            copy_opt_field(&v, &["prompt", "lastUserInput", "userPrompt"], "prompt", &mut fields);
            let translated = Value::obj(fields).to_json();
            let out = hook::run_hook_with_praxis(
                cfg,
                project,
                "session-start",
                &translated,
                deps,
                praxis_run,
            )?;
            Ok(extract_additional_context(&out)
                .map(|t| inject_system_message(&t))
                .unwrap_or_else(|| "{}".to_string()))
        }
        "pre-invocation" | "prompt-submit" => {
            let inv = v.get("invocationNum").and_then(Value::as_i64).unwrap_or(0);
            let prompt = ["lastUserInput", "prompt", "userPrompt"]
                .iter()
                .map(|k| field_str(&v, k))
                .find(|s| !s.is_empty());
            let mut parts = drain_queue(&deps.state, project, session);
            if inv == 0 {
                let mut fields = base_claude_stdin(&v, project);
                if let Some(p) = prompt {
                    fields.push(("prompt", Value::str(p)));
                }
                let translated = Value::obj(fields).to_json();
                let out = hook::run_hook_with(cfg, project, "prompt-submit", &translated, deps)?;
                if let Some(ctx) = extract_additional_context(&out) {
                    parts.insert(0, ctx);
                }
            }
            if parts.is_empty() {
                Ok("{}".to_string())
            } else {
                Ok(inject_system_message(&parts.join("\n\n")))
            }
        }
        "pre-tool" => run_agy_pre_tool(cfg, project, &v, session, deps),
        "post-tool" => run_agy_post_tool(cfg, project, &v, stdin, session, deps),
        "subagent-start" => {
            let mut fields = base_claude_stdin(&v, project);
            for (src, dst) in [
                (&["writeSet", "write_set", "scope"][..], "write_set"),
                (&["domainPacks", "domain_packs", "playbooks"], "domain_packs"),
                (&["verificationContract", "verification_contract"], "verification_contract"),
                (&["riskTier", "risk_tier"], "risk_tier"),
                (&["couplingZone", "coupling_zone"], "coupling_zone"),
                (&["handoffBrief", "handoff_brief", "briefPath", "brief_path"], "handoff_brief"),
                (&["waveId", "wave_id"], "wave_id"),
                (&["generation"], "generation"),
                (&["surgicalRound", "surgical_round"], "surgical_round"),
            ] {
                copy_opt_field(&v, src, dst, &mut fields);
            }
            let translated = Value::obj(fields).to_json();
            let out = hook::run_hook_with_praxis(
                cfg,
                project,
                "subagent-start",
                &translated,
                deps,
                praxis_run,
            )?;
            Ok(extract_additional_context(&out)
                .map(|t| inject_system_message(&t))
                .unwrap_or_else(|| "{}".to_string()))
        }
        "subagent-stop" => {
            let mut fields = base_claude_stdin(&v, project);
            for (src, dst) in [
                (&["agentTranscriptPath", "agent_transcript_path"][..], "agent_transcript_path"),
                (&["lastAssistantMessage", "last_assistant_message"], "last_assistant_message"),
                (&["terminationReason", "termination_reason"], "termination_reason"),
                (&["stopReason", "stop_reason"], "stop_reason"),
                (&["continuationActive", "stop_hook_active"], "stop_hook_active"),
                (&["failed"], "failed"),
                (&["timedOut", "timed_out"], "timed_out"),
                (&["exitCode", "exit_code"], "exit_code"),
                (&["status"], "status"),
                (&["writeSet", "write_set", "scope"], "write_set"),
                (&["riskTier", "risk_tier"], "risk_tier"),
                (&["couplingZone", "coupling_zone"], "coupling_zone"),
                (&["verificationContract", "verification_contract"], "verification_contract"),
                (&["waveId", "wave_id"], "wave_id"),
                (&["generation"], "generation"),
                (&["surgicalRound", "surgical_round"], "surgical_round"),
                (&["subagentConversationId", "conversation_id"], "conversation_id"),
            ] {
                copy_opt_field(&v, src, dst, &mut fields);
            }
            let translated = Value::obj(fields).to_json();
            let out = hook::run_hook_with_praxis(
                cfg,
                project,
                "subagent-stop",
                &translated,
                deps,
                praxis_run,
            )?;
            Ok(agy_stop_reply(&out))
        }
        "pre-compact" => {
            let translated = Value::obj(base_claude_stdin(&v, project)).to_json();
            let out = hook::run_hook_with(cfg, project, "pre-compact", &translated, deps)?;
            Ok(inject_system_message(&out))
        }
        "post-compact" => {
            let mut fields = base_claude_stdin(&v, project);
            copy_opt_field(
                &v,
                &["compactSummary", "compact_summary", "summary"],
                "compact_summary",
                &mut fields,
            );
            let translated = Value::obj(fields).to_json();
            let _ = hook::run_hook_with(cfg, project, "post-compact", &translated, deps)?;
            let brief = crate::portable_brief::build_post_compact_brief(
                cfg,
                project,
                &cfg.main_agent,
                deps.harness.as_deref(),
                deps.run,
            );
            Ok(inject_system_message(&brief))
        }
        "stop" => {
            let reason = field_str(&v, "terminationReason");
            if !reason.is_empty() && reason != "NO_TOOL_CALL" {
                if crate::gates::failed_stop_reason(&v).is_some() {
                    let stop_input = crate::praxis::StopInput {
                        session,
                        agent_id: "",
                        agent_name: &cfg.main_agent,
                        role: &cfg.main_agent,
                        host: "agy",
                        abnormal: true,
                        had_activity: true,
                    };
                    hook::praxis_stop(cfg, project, &deps.state, &stop_input, deps, praxis_run);
                }
                return Ok(allow_decision());
            }
            let mut fields = base_claude_stdin(&v, project);
            let active = v
                .get("continuationActive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            fields.push(("stop_hook_active", Value::Bool(active)));
            for (src, dst) in [
                (&["terminationReason", "termination_reason"][..], "termination_reason"),
                (&["stopReason", "stop_reason"], "stop_reason"),
                (&["status"], "status"),
                (&["failed"], "failed"),
                (&["timedOut", "timed_out"], "timed_out"),
                (&["exitCode", "exit_code"], "exit_code"),
            ] {
                copy_opt_field(&v, src, dst, &mut fields);
            }
            let translated = Value::obj(fields).to_json();
            let out =
                hook::run_hook_with_praxis(cfg, project, "stop", &translated, deps, praxis_run)?;
            Ok(agy_stop_reply(&out))
        }
        other => Err(format!(
            "unknown AGY hook event \"{other}\"; use session-start, pre-invocation, pre-tool, post-tool, subagent-start, subagent-stop, pre-compact, post-compact or stop"
        )),
    }
}
