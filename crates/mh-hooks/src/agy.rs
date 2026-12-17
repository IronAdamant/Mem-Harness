//! Antigravity (AGY) hook protocol and transcript adapters.
//!
//! AGY invokes lifecycle hooks with camelCase protojson on stdin (with process
//! cwd set to the folder containing `hooks.json`, while the workspace path is
//! in stdin `cwd` / `workspacePaths[0]`) and parses stdout strictly as
//! protojson. This module translates AGY hook payloads to and from the
//! core [`crate::hook`] events, and parses AGY `transcript.jsonl` records for
//! token usage ([`crate::context`], [`crate::spend`]) and turn analysis
//! ([`crate::memory`]).

use crate::context::Usage;
use crate::hook::{self, Deps};
use crate::memory::{names_memory_folder, runs_git_commit, Turn, SHELL_TOOLS};
use mh_core::config::BriefConfig;
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};

/// PreToolUse matcher for AGY file-editing tools, shell commands (`run_command`),
/// and `harness_measure`/`harness_call` wrappers.
pub const AGY_GATE_MATCHER: &str = "write_file|edit_file|write_to_file|replace_file_content|multi_replace_file_content|run_command|.*harness_measure|.*harness_call|call_mcp_tool";

/// PreToolUse matcher for AGY subagent dispatch/message tools (per-diff reviewer gate).
pub const AGY_DISPATCH_MATCHER: &str =
    "invoke_subagent|dispatch_subagent|swarm|Agent|Task|SendMessage";

/// PostToolUse matcher for AGY file-editing tools, `run_command` (for Chisel
/// capture), and MCP mechanical-gate / Two-Phase Closure tools (direct or
/// wrapped via `harness_call` / `call_mcp_tool`).
pub const AGY_POST_TOOL_MATCHER: &str = "write_file|edit_file|write_to_file|replace_file_content|multi_replace_file_content|run_command|.*(trammel_verify_step|chisel_record_result|chisel_diff_impact|wikifier_record_changes?|harness_call|call_mcp_tool)";

/// Returns true when `stdin` looks like an AGY camelCase hook JSON payload.
pub fn is_agy_payload(stdin: &str) -> bool {
    let Ok(v) = mh_json::parse(stdin.trim()) else {
        return false;
    };
    v.get("hookEventName").is_some()
        || v.get("conversationId").is_some()
        || v.get("toolCall").is_some()
        || v.get("invocationNum").is_some()
        || v.get("terminationReason").is_some()
        || v.get("subagentId").is_some()
        || v.get("subagentType").is_some()
        || v.get("compactSummary").is_some()
        || v.get("agentTranscriptPath").is_some()
        || v.get("continuationActive").is_some()
}

/// Extracts the workspace/project directory from an AGY hook stdin payload.
pub fn project_root_from_stdin(stdin: &str) -> Option<PathBuf> {
    let v = mh_json::parse(stdin.trim()).ok()?;
    if let Some(cwd) = v
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(cwd));
    }
    v.get("workspacePaths")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn clean_key(s: &str) -> String {
    let s = if s.trim().is_empty() {
        "default"
    } else {
        s.trim()
    };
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

fn queue_file(state: &Path, session: &str) -> PathBuf {
    state.join(format!("agy-queue-{}.json", clean_key(session)))
}

fn enqueue(state: &Path, session: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let path = queue_file(state, session);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut items: Vec<Value> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| mh_json::parse(s.trim()).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    items.push(Value::str(text));
    let _ = std::fs::write(&path, Value::Array(items).to_json());
}

fn drain_queue(state: &Path, session: &str) -> Vec<String> {
    let path = queue_file(state, session);
    if !path.exists() {
        return Vec::new();
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let taken = path.with_extension(format!("taken-{}-{nanos}", std::process::id()));
    if std::fs::rename(&path, &taken).is_err() {
        return Vec::new();
    }
    let raw = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    let Ok(v) = mh_json::parse(raw.trim()) else {
        return Vec::new();
    };
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn map_tool_name(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "write_file" | "write_to_file" => "Write".to_string(),
        "edit_file" | "replace_file_content" | "multi_replace_file_content" => "Edit".to_string(),
        "run_command" => "Bash".to_string(),
        _ => name.trim().to_string(),
    }
}

/// Unwrap JSON-quoted strings that AGY transcripts occasionally store in `args`.
fn unquote_arg(s: &str) -> String {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        if let Ok(Value::Str(inner)) = mh_json::parse(t) {
            return inner;
        }
    }
    t.to_string()
}

fn extract_file_path(args: Option<&Value>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    for key in ["Path", "TargetFile", "path", "file_path", "target_file"] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            let p = unquote_arg(s);
            if !p.is_empty() {
                return p;
            }
        }
    }
    String::new()
}

fn extract_additional_context(reply: &str) -> Option<String> {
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

fn allow_decision() -> String {
    Value::obj(vec![("decision", Value::str("allow"))]).to_json()
}

fn field_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn base_claude_stdin(v: &Value, project: &Path) -> Vec<(&'static str, Value)> {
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
    let agent_id = ["agentId", "subagentId", "agent_id"]
        .iter()
        .map(|k| field_str(v, k))
        .find(|s| !s.is_empty())
        .unwrap_or("");
    if !agent_id.is_empty() {
        fields.push(("agent_id", Value::str(agent_id)));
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

fn copy_opt_field(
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
    let ready = |c: &Config, p: &Path| crate::ready::check(c, p);
    let feed = |input: &str, cwd: &Path, timeout: std::time::Duration| {
        crate::run::run_command_input("libellus", &["spend", "--stdin"], cwd, timeout, input)
    };
    let deps = Deps {
        run: &crate::run_command,
        ready: &ready,
        harness: mh_core::inbox::harness_dir(project),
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

fn run_agy_hook_inner(
    cfg: &Config,
    project: &Path,
    event: &str,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> Result<String, String> {
    let v = mh_json::parse(stdin.trim()).unwrap_or_else(|_| Value::obj(vec![]));
    let session = field_str(&v, "conversationId");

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
            let mut parts = drain_queue(&deps.state, session);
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
        "pre-tool" => {
            let tc = v.get("toolCall");
            let raw_name = tc
                .and_then(|t| t.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mapped = map_tool_name(raw_name);
            let is_dispatch = crate::gates::DISPATCH_TOOLS.contains(&raw_name)
                || crate::gates::DISPATCH_TOOLS.contains(&mapped.as_str());
            let is_shell = crate::gates::SHELL_TOOLS.contains(&raw_name)
                || crate::gates::SHELL_TOOLS.contains(&mapped.as_str());
            let is_measure_or_wrap = raw_name.ends_with("harness_measure")
                || is_harness_call(raw_name)
                || raw_name == "call_mcp_tool";
            let mut fields = base_claude_stdin(&v, project);
            if is_dispatch || is_shell || is_measure_or_wrap {
                fields.push(("tool_name", Value::str(raw_name)));
                let args = tc
                    .and_then(|t| t.get("args"))
                    .cloned()
                    .unwrap_or_else(|| Value::obj(vec![]));
                fields.push(("tool_input", args));
            } else {
                let path = extract_file_path(tc.and_then(|t| t.get("args")));
                if path.is_empty() || (mapped != "Write" && mapped != "Edit") {
                    return Ok(allow_decision());
                }
                fields.push(("tool_name", Value::str(mapped)));
                fields.push((
                    "tool_input",
                    Value::obj(vec![("file_path", Value::str(path))]),
                ));
            }
            let translated = Value::obj(fields).to_json();
            let out = hook::run_hook_with(cfg, project, "pre-tool", &translated, deps)?;
            let Ok(res) = mh_json::parse(out.trim()) else {
                return Ok(allow_decision());
            };
            if res
                .get("hookSpecificOutput")
                .and_then(|h| h.get("permissionDecision"))
                .and_then(Value::as_str)
                == Some("deny")
            {
                let reason = res
                    .get("hookSpecificOutput")
                    .and_then(|h| h.get("permissionDecisionReason"))
                    .and_then(Value::as_str)
                    .unwrap_or("Blocked by Mem-Harness gate.");
                return Ok(Value::obj(vec![
                    ("decision", Value::str("deny")),
                    ("reason", Value::str(reason)),
                ])
                .to_json());
            }
            if let Some(warn) = res
                .get("systemMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                enqueue(&deps.state, session, warn);
            }
            Ok(allow_decision())
        }
        "post-tool" => {
            let tc = v.get("toolCall");
            let raw_name = tc
                .and_then(|t| t.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let mapped = map_tool_name(raw_name);
            let path = extract_file_path(tc.and_then(|t| t.get("args")));
            if mapped == "Bash" && cfg.backend("chisel").is_some() {
                let cli = cfg
                    .backend("chisel")
                    .and_then(|b| b.ready.as_ref())
                    .and_then(|r| r.command.first())
                    .map(String::as_str)
                    .unwrap_or("chisel");
                let _ = crate::run::run_command_input(
                    cli,
                    &["capture", "--hook", "--host", "agy"],
                    project,
                    std::time::Duration::from_secs(5),
                    stdin,
                );
            }
            let mut fields = base_claude_stdin(&v, project);
            fields.push(("tool_name", Value::str(mapped)));
            if !path.is_empty() {
                let mut input = tc
                    .and_then(|t| t.get("args"))
                    .filter(|a| a.as_object().is_some())
                    .cloned()
                    .unwrap_or_else(|| Value::obj(vec![]));
                input.set("file_path", Value::str(path));
                fields.push(("tool_input", input));
            } else if let Some(args) = tc.and_then(|t| t.get("args")).filter(|a| !a.is_null()) {
                fields.push(("tool_input", args.clone()));
            }
            let before_resp = fields.len();
            copy_opt_field(
                &v,
                &["toolResponse", "toolResult", "tool_response", "result"],
                "tool_response",
                &mut fields,
            );
            if fields.len() == before_resp {
                if let Some(tc_val) = tc {
                    copy_opt_field(
                        tc_val,
                        &[
                            "toolResponse",
                            "toolResult",
                            "tool_response",
                            "response",
                            "result",
                        ],
                        "tool_response",
                        &mut fields,
                    );
                }
            }
            let before_err = fields.len();
            copy_opt_field(&v, &["isError", "is_error"], "is_error", &mut fields);
            if fields.len() == before_err {
                if let Some(tc_val) = tc {
                    copy_opt_field(tc_val, &["isError", "is_error"], "is_error", &mut fields);
                }
            }
            let translated = Value::obj(fields).to_json();
            let out = hook::run_hook_with(cfg, project, "post-tool", &translated, deps)?;
            if let Some(ctx) = extract_additional_context(&out) {
                enqueue(&deps.state, session, &ctx);
            }
            Ok("{}".to_string())
        }
        "subagent-start" => {
            let mut fields = base_claude_stdin(&v, project);
            copy_opt_field(&v, &["writeSet", "write_set", "scope"], "write_set", &mut fields);
            copy_opt_field(
                &v,
                &["domainPacks", "domain_packs", "playbooks"],
                "domain_packs",
                &mut fields,
            );
            copy_opt_field(
                &v,
                &["verificationContract", "verification_contract"],
                "verification_contract",
                &mut fields,
            );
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
            copy_opt_field(
                &v,
                &["agentTranscriptPath", "agent_transcript_path"],
                "agent_transcript_path",
                &mut fields,
            );
            copy_opt_field(
                &v,
                &["lastAssistantMessage", "last_assistant_message"],
                "last_assistant_message",
                &mut fields,
            );
            copy_opt_field(
                &v,
                &["terminationReason", "termination_reason"],
                "termination_reason",
                &mut fields,
            );
            copy_opt_field(
                &v,
                &["continuationActive", "stop_hook_active"],
                "stop_hook_active",
                &mut fields,
            );
            copy_opt_field(&v, &["failed"], "failed", &mut fields);
            copy_opt_field(&v, &["timedOut", "timed_out"], "timed_out", &mut fields);
            copy_opt_field(&v, &["exitCode", "exit_code"], "exit_code", &mut fields);
            copy_opt_field(&v, &["status"], "status", &mut fields);
            copy_opt_field(&v, &["writeSet", "write_set", "scope"], "write_set", &mut fields);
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
            Ok("{}".to_string())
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

/// Parse one AGY `transcript.jsonl` `PLANNER_RESPONSE` line into [`Usage`].
pub fn parse_agy_usage(line: &str) -> Option<Usage> {
    if !line.contains("\"PLANNER_RESPONSE\"")
        || (!line.contains("\"input_tokens\"")
            && !line.contains("\"output_tokens\"")
            && !line.contains("\"cache_read_tokens\""))
    {
        return None;
    }
    let v = mh_json::parse(line).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
        return None;
    }
    let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
    let input = n("input_tokens");
    let output = n("output_tokens");
    let cache_read = n("cache_read_tokens");
    if input == 0 && output == 0 && cache_read == 0 {
        return None;
    }
    let at = v
        .get("created_at")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let step = v.get("step_index").and_then(Value::as_i64)?;
    let key = if at.is_empty() {
        format!("agy-step-{step}")
    } else {
        format!("agy-{at}-s{step}")
    };
    Some(Usage {
        key,
        model: v
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        input,
        output,
        cache_read,
        cache_write: 0,
        at,
    })
}

fn matches_save_tool(name: &str, save_tools: &[String]) -> bool {
    let base = name.rsplit("__").next().unwrap_or(name);
    save_tools.iter().any(|t| {
        base == t
            || base
                .strip_suffix(t.as_str())
                .is_some_and(|p| p.ends_with('_') || p.ends_with(':') || p.ends_with('/'))
    })
}

fn is_harness_call(name: &str) -> bool {
    let base = name.rsplit("__").next().unwrap_or(name);
    base == "harness_call"
        || base
            .strip_suffix("harness_call")
            .is_some_and(|p| p.ends_with('_') || p.ends_with(':') || p.ends_with('/'))
}

/// Apply one AGY `transcript.jsonl` entry (`USER_INPUT` or `PLANNER_RESPONSE`)
/// to `turn`. Returns true when the entry was recognized as an AGY record.
pub fn parse_agy_turn_line(v: &Value, brief: &BriefConfig, turn: &mut Turn) -> bool {
    match v.get("type").and_then(Value::as_str) {
        Some("USER_INPUT") => {
            *turn = Turn {
                started: true,
                ..Turn::default()
            };
            true
        }
        Some("PLANNER_RESPONSE") => {
            if let Some(calls) = v.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let name = call.get("name").and_then(Value::as_str).unwrap_or("");
                    let mapped = map_tool_name(name);
                    let edit = brief.edit_tools.iter().any(|t| t == name || t == &mapped);
                    let is_shell =
                        SHELL_TOOLS.contains(&name) || SHELL_TOOLS.contains(&mapped.as_str());
                    let args = call.get("args");
                    let saved_via_harness = is_harness_call(name)
                        && args
                            .and_then(|a| a.get("tool"))
                            .and_then(Value::as_str)
                            .map(unquote_arg)
                            .is_some_and(|t| matches_save_tool(&t, &brief.save_tools));
                    turn.edited |= edit;
                    turn.shell |= is_shell;
                    turn.saved |= matches_save_tool(name, &brief.save_tools) || saved_via_harness;
                    if is_shell {
                        let cmd = args
                            .and_then(|a| a.get("CommandLine").or_else(|| a.get("command")))
                            .and_then(Value::as_str)
                            .map(unquote_arg)
                            .unwrap_or_default();
                        turn.committed |= runs_git_commit(&cmd);
                        turn.saved |= names_memory_folder(&cmd);
                    }
                    if edit {
                        let p = extract_file_path(args);
                        if !p.is_empty() {
                            turn.paths.push(p);
                        }
                    }
                }
            }
            if let Some(text) = v
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                turn.last_text = text.to_string();
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ready::Readiness;
    use std::time::Duration;

    fn no_cmd(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
        Err(format!("{p} not found"))
    }

    fn no_feed(_: &str, _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
        Err("libellus not found".into())
    }

    #[test]
    fn detects_agy_payload_and_extracts_project_root() {
        let s = r#"{"conversationId":"c-1","cwd":"/work/engine","hookEventName":"SessionStart"}"#;
        assert!(is_agy_payload(s));
        assert_eq!(
            project_root_from_stdin(s),
            Some(PathBuf::from("/work/engine"))
        );
        let fallback = r#"{"conversationId":"c-1","workspacePaths":["/work/ws"]}"#;
        assert_eq!(
            project_root_from_stdin(fallback),
            Some(PathBuf::from("/work/ws"))
        );
        let claude = r#"{"session_id":"s-1","tool_name":"Edit","tool_input":{"file_path":"a.rs"}}"#;
        assert!(!is_agy_payload(claude));
    }

    #[test]
    fn parses_agy_transcript_usage_and_turns() {
        let line = r#"{"step_index":39,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-11T20:36:01Z","model":"gemini-4-neon-high","input_tokens":6618,"cache_read_tokens":83764,"output_tokens":2953,"content":"I decided to keep zero deps.","tool_calls":[{"name":"edit_file","args":{"Path":"\"/work/AGENTS.md\""}},{"name":"run_command","args":{"CommandLine":"\"git commit -m ok\""}}]}"#;
        let u = parse_agy_usage(line).expect("usage parsed");
        assert_eq!(u.model, "gemini-4-neon-high");
        assert_eq!(u.context(), 6618 + 83764);
        assert_eq!(u.output, 2953);
        assert_eq!(u.key, "agy-2026-12-11T20:36:01Z-s39");

        let cfg = Config::builtin();
        let jsonl =
            format!("{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"go\"}}\n{line}\n");
        let turn = crate::memory::last_turn(&jsonl, &cfg.brief);
        assert!(turn.started);
        assert!(turn.edited);
        assert!(turn.shell);
        assert!(turn.committed);
        assert_eq!(turn.paths, vec!["/work/AGENTS.md"]);
        assert_eq!(turn.last_text, "I decided to keep zero deps.");

        // Omitted input_tokens (proto3 zero-elision) still parses when cache_read_tokens > 0.
        let cached_only = r#"{"step_index":40,"type":"PLANNER_RESPONSE","created_at":"2026-12-11T20:37:00Z","model":"gemini-4-neon-high","cache_read_tokens":5000,"output_tokens":120}"#;
        let u2 = parse_agy_usage(cached_only).expect("cached-only usage parsed");
        assert_eq!(u2.context(), 5000);
        assert_eq!(u2.output, 120);

        // AGY single-underscore MCP names and harness_call both count as saves.
        let save_single = r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"mcp_mem-harness_libellus_note","args":{}}]}"#;
        let t_single = crate::memory::last_turn(
            &format!("{{\"step_index\":0,\"type\":\"USER_INPUT\"}}\n{save_single}\n"),
            &cfg.brief,
        );
        assert!(t_single.saved);

        let save_harness = r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"mcp_mem-harness_harness_call","args":{"tool":"\"relatum_new\""}}]}"#;
        let t_harness = crate::memory::last_turn(
            &format!("{{\"step_index\":0,\"type\":\"USER_INPUT\"}}\n{save_harness}\n"),
            &cfg.brief,
        );
        assert!(t_harness.saved);

        // Non-delimited suffix must not falsely match a save tool.
        let not_save = r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"xlibellus_note","args":{}}]}"#;
        let t_not = crate::memory::last_turn(
            &format!("{{\"step_index\":0,\"type\":\"USER_INPUT\"}}\n{not_save}\n"),
            &cfg.brief,
        );
        assert!(!t_not.saved);
    }

    #[test]
    fn post_tool_queues_first_edit_hint_and_pre_invocation_drains_it() {
        let mut cfg = Config::builtin();
        cfg.brief_sections.clear();
        let dir = std::env::temp_dir().join(format!("mh-agy-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
        let deps = Deps {
            run: &no_cmd,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &no_feed,
            now: 1_000_000,
        };
        let post_in = r#"{"conversationId":"conv-9","cwd":".","hookEventName":"PostToolUse","toolCall":{"id":"t1","name":"edit_file","args":{"Path":"src/lib.rs"}}}"#;
        let post_out = run_agy_hook_with(&cfg, &dir, "post-tool", post_in, &deps).unwrap();
        assert_eq!(post_out, "{}");

        let pre_in = r#"{"conversationId":"conv-9","cwd":".","hookEventName":"PreInvocation","invocationNum":1}"#;
        let pre_out = run_agy_hook_with(&cfg, &dir, "pre-invocation", pre_in, &deps).unwrap();
        let parsed = mh_json::parse(&pre_out).unwrap();
        let msg = parsed
            .get("injectSteps")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|s| s.get("systemMessage"))
            .and_then(|s| s.get("systemMessage"))
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(msg.contains("first edit"), "{pre_out}");

        let pre_out2 = run_agy_hook_with(&cfg, &dir, "pre-invocation", pre_in, &deps).unwrap();
        assert_eq!(pre_out2, "{}");

        let pre_tool_in = r#"{"conversationId":"conv-9","cwd":".","hookEventName":"PreToolUse","toolCall":{"id":"t2","name":"edit_file","args":{"Path":"src/lib.rs"}}}"#;
        assert_eq!(
            run_agy_hook_with(&cfg, &dir, "pre-tool", pre_tool_in, &deps).unwrap(),
            r#"{"decision":"allow"}"#
        );

        let stop_cancel =
            r#"{"conversationId":"conv-9","cwd":".","terminationReason":"USER_CANCELED"}"#;
        assert_eq!(
            run_agy_hook_with(&cfg, &dir, "stop", stop_cancel, &deps).unwrap(),
            r#"{"decision":"allow"}"#
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn agy_matchers_cover_every_dispatch_and_mcp_gate_tool() {
        let dispatch: Vec<&str> = AGY_DISPATCH_MATCHER.split('|').collect();
        for tool in crate::gates::DISPATCH_TOOLS {
            assert!(
                dispatch.contains(tool),
                "AGY_DISPATCH_MATCHER missing {tool}: {AGY_DISPATCH_MATCHER}"
            );
        }
        for tool in [
            "trammel_verify_step",
            "chisel_record_result",
            "chisel_diff_impact",
            "wikifier_record_changes?",
            "harness_call",
            "call_mcp_tool",
        ] {
            assert!(
                AGY_POST_TOOL_MATCHER.contains(tool),
                "AGY_POST_TOOL_MATCHER missing {tool}: {AGY_POST_TOOL_MATCHER}"
            );
        }
        assert!(
            AGY_GATE_MATCHER.split('|').any(|t| t == "run_command"),
            "AGY_GATE_MATCHER missing run_command: {AGY_GATE_MATCHER}"
        );
    }

    #[test]
    fn pre_invocation_non_coding_prompt_delivers_pending_lead_news_and_blocks_subagent_measure() {
        let dir = std::env::temp_dir().join(format!("mh-agy-lead-news-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config::builtin();
        let no_cmd = |_: &str, _: &[&str], _: &Path, _: std::time::Duration| -> Result<_, String> {
            Err("no".into())
        };
        let ready = |_: &Config, _: &Path| Vec::new();
        let no_feed = |_: &str, _: &Path, _: std::time::Duration| Err("no".into());
        let deps = Deps {
            run: &no_cmd,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &no_feed,
            now: 1_000_000,
        };
        crate::handback::tell_lead(&deps.state, "conv-news", "- builder-1 handed back");
        let qa = r#"{"conversationId":"conv-news","cwd":".","hookEventName":"PreInvocation","invocationNum":0,"lastUserInput":"what happened to the other agents?"}"#;
        let out = run_agy_hook_with(&cfg, &dir, "pre-invocation", qa, &deps).unwrap();
        assert!(
            out.contains("builder-1 handed back"),
            "AGY PreInvocation must deliver pending lead news on non-coding prompts: {out}"
        );
        // Sub-agent calling harness_measure or shell mem-harness measure must be denied.
        let sub_measure = r#"{"conversationId":"conv-news","cwd":".","hookEventName":"PreToolUse","subagentId":"sub-1","toolCall":{"id":"t1","name":"mcp__mem-harness__harness_measure","args":{}}}"#;
        let denied = run_agy_hook_with(&cfg, &dir, "pre-tool", sub_measure, &deps).unwrap();
        assert!(denied.contains("\"deny\""), "{denied}");
        let sub_wrap = r#"{"conversationId":"conv-news","cwd":".","hookEventName":"PreToolUse","subagentId":"sub-1","toolCall":{"id":"t2","name":"mcp__mem-harness__harness_call","args":{"tool":"harness_measure","arguments":{}}}}"#;
        let denied2 = run_agy_hook_with(&cfg, &dir, "pre-tool", sub_wrap, &deps).unwrap();
        assert!(denied2.contains("\"deny\""), "{denied2}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
