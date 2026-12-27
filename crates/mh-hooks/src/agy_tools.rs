//! Antigravity (AGY) `pre-tool` and `post-tool` event translators
//! extracted from [`crate::agy`] for modularity (`MH2-3`, `MH2-10`).

use super::agy_queue::enqueue;
use super::agy_transcript::{extract_file_path, is_measure_or_mcp_wrapper, map_tool_name};
use super::{
    allow_decision, base_claude_stdin, copy_opt_field, deny_decision, extract_additional_context,
};
use crate::hook::{self, Deps};
use mh_core::Config;
use mh_json::Value;
use std::path::Path;

/// Returns true when raw stdin bytes (including truncated `>1 MiB`, over-depth,
/// or invalid-UTF-8 tail payloads) contain an AGY hook signature key at JSON
/// top-level depth 1 (`"hookEventName"`, `"toolCall"`, `"conversationId"`, `C2-RT-9`).
pub fn has_agy_signature_bytes(raw: &[u8]) -> bool {
    let mut i = 0usize;
    let len = raw.len();
    while i < len && raw[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= len || raw[i] != b'{' {
        return false;
    }
    let mut depth = 0usize;
    while i < len {
        match raw[i] {
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'"' => {
                let start = i + 1;
                i += 1;
                let mut escaped = false;
                while i < len {
                    let b = raw[i];
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        break;
                    }
                    i += 1;
                }
                let end = i;
                if i < len {
                    i += 1;
                }
                if depth == 1 {
                    let mut j = i;
                    while j < len && raw[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len
                        && raw[j] == b':'
                        && matches!(
                            &raw[start..end],
                            b"hookEventName" | b"toolCall" | b"conversationId"
                        )
                    {
                        return true;
                    }
                }
            }
            _ => i += 1,
        }
    }
    false
}

pub(super) fn run_agy_pre_tool(
    cfg: &Config,
    project: &Path,
    v: &Value,
    session: &str,
    deps: &Deps,
) -> Result<String, String> {
    // C2-CB-4: fail closed whenever `toolCall`, `toolCall.name`, or `toolCall.args`
    // has a malformed/swapped type (null/array/non-string name or array/non-object args).
    let Some(tc) = v.get("toolCall").filter(|t| t.as_object().is_some()) else {
        return Ok(deny_decision(
            "PreToolUse hook refused missing or non-object `toolCall` (fail-closed).",
        ));
    };
    let Some(raw_name) = tc
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(deny_decision(
            "PreToolUse hook refused missing or non-string `toolCall.name` (fail-closed).",
        ));
    };
    let args = match crate::gates::parse_tool_args_object(tc.get("args")) {
        Ok(obj) => obj,
        Err(why) => {
            return Ok(deny_decision(&format!(
                "PreToolUse hook refused malformed `toolCall.args` (fail-closed): {why}"
            )));
        }
    };
    // C2-RT-7: normalize camelCase/PascalCase tool names to canonical snake_case
    // before dispatch/shell/edit classification.
    let norm_name = crate::gates::normalize_tool_name(raw_name);
    let mapped = map_tool_name(raw_name);
    let is_dispatch = crate::gates::is_dispatch_tool(raw_name)
        || crate::gates::is_dispatch_tool(&norm_name)
        || crate::gates::is_dispatch_tool(&mapped);
    let is_shell = crate::gates::is_shell_tool(raw_name)
        || crate::gates::is_shell_tool(&norm_name)
        || crate::gates::is_shell_tool(&mapped);
    let is_measure_or_wrap = is_measure_or_mcp_wrapper(raw_name);
    let is_workflow_or_task = matches!(norm_name.as_str(), "run_workflow" | "manage_task");
    let mut fields = base_claude_stdin(v, project);
    if is_dispatch || is_shell || is_measure_or_wrap || is_workflow_or_task {
        let forwarded = if is_shell || is_workflow_or_task {
            norm_name.as_str()
        } else {
            raw_name
        };
        fields.push(("tool_name", Value::str(forwarded)));
        fields.push(("tool_input", args));
    } else {
        let is_patch = norm_name == "apply_patch";
        let is_multi = norm_name == "multi_edit" || norm_name == "multiedit";
        let is_move_like = matches!(
            norm_name.as_str(),
            "move_file" | "rename_file" | "copy_file"
        );
        if mapped != "Write" && mapped != "Edit" && !is_patch && !is_move_like {
            return Ok(allow_decision());
        }
        let path = extract_file_path(Some(&args));
        fields.push((
            "tool_name",
            Value::str(if is_patch {
                "apply_patch"
            } else if is_multi {
                "MultiEdit"
            } else if is_move_like {
                raw_name
            } else {
                &mapped
            }),
        ));
        let mut tool_input = args;
        let has_nonempty_fp = tool_input
            .get("file_path")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        if !path.is_empty() && !has_nonempty_fp {
            tool_input.set("file_path", Value::str(path));
        }
        fields.push(("tool_input", tool_input));
    }
    let translated = Value::obj(fields).to_json();
    let out = hook::run_hook_with(cfg, project, "pre-tool", &translated, deps)?;
    let Ok(res) = mh_json::parse(out.trim()) else {
        return Ok(deny_decision(
            "PreToolUse gate returned unparseable decision (fail-closed).",
        ));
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
        enqueue(&deps.state, project, session, warn);
    }
    Ok(allow_decision())
}

pub(super) fn run_agy_post_tool(
    cfg: &Config,
    project: &Path,
    v: &Value,
    stdin: &str,
    session: &str,
    deps: &Deps,
) -> Result<String, String> {
    let tc = v.get("toolCall");
    let raw_name = tc
        .and_then(|t| t.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mapped = map_tool_name(raw_name);
    let parsed_args = crate::gates::parse_tool_args_object(tc.and_then(|t| t.get("args"))).ok();
    let args_ref = parsed_args
        .as_ref()
        .or_else(|| tc.and_then(|t| t.get("args")));
    let path = extract_file_path(args_ref);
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
    let mut fields = base_claude_stdin(v, project);
    fields.push(("tool_name", Value::str(mapped)));
    if !path.is_empty() {
        let mut input = args_ref
            .filter(|a| a.as_object().is_some())
            .cloned()
            .unwrap_or_else(|| Value::obj(vec![]));
        input.set("file_path", Value::str(path));
        fields.push(("tool_input", input));
    } else if let Some(args) = args_ref.filter(|a| !a.is_null()) {
        fields.push(("tool_input", args.clone()));
    }
    let before_resp = fields.len();
    copy_opt_field(
        v,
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
    copy_opt_field(v, &["isError", "is_error"], "is_error", &mut fields);
    if fields.len() == before_err {
        if let Some(tc_val) = tc {
            copy_opt_field(tc_val, &["isError", "is_error"], "is_error", &mut fields);
        }
    }
    let translated = Value::obj(fields).to_json();
    let out = hook::run_hook_with(cfg, project, "post-tool", &translated, deps)?;
    if let Some(ctx) = extract_additional_context(&out) {
        enqueue(&deps.state, project, session, &ctx);
    }
    Ok("{}".to_string())
}
