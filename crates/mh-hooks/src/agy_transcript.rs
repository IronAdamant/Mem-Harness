//! Antigravity (AGY) tool/argument normalization and `transcript.jsonl` parsers
//! extracted from [`crate::agy`] (`MH2-3`).

use crate::context::Usage;
use crate::memory::{names_memory_folder, runs_git_commit, Turn, SHELL_TOOLS};
use mh_core::config::BriefConfig;
use mh_json::Value;

pub(super) fn map_tool_name(name: &str) -> String {
    match crate::gates::normalize_tool_name(name).as_str() {
        "write_file" | "write_to_file" | "write" => "Write".to_string(),
        "edit_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "delete_file"
        | "remove_file"
        | "apply_patch"
        | "edit"
        | "multiedit"
        | "multi_edit"
        | "notebookedit"
        | "notebook_edit" => "Edit".to_string(),
        "run_command" => "Bash".to_string(),
        _ => name.trim().to_string(),
    }
}

/// Unwrap JSON-quoted strings that AGY transcripts occasionally store in `args`.
pub(super) fn unquote_arg(s: &str) -> String {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        if let Ok(Value::Str(inner)) = mh_json::parse(t) {
            return inner;
        }
    }
    t.to_string()
}

pub(super) fn extract_file_path(args: Option<&Value>) -> String {
    let Some(pairs) = args.and_then(Value::as_object) else {
        return String::new();
    };
    const PATH_KEYS: &[&str] = &[
        "path",
        "targetfile",
        "target_file",
        "absolutepath",
        "absolute_path",
        "notebookpath",
        "notebook_path",
        "filepath",
        "file_path",
    ];
    for wanted in PATH_KEYS {
        let want_norm = crate::gates::normalize_tool_name(wanted);
        for (k, v) in pairs {
            if k.eq_ignore_ascii_case(wanted) || crate::gates::normalize_tool_name(k) == want_norm {
                if let Some(s) = v.as_str() {
                    let p = unquote_arg(s);
                    if !p.is_empty() {
                        return p;
                    }
                }
            }
        }
    }
    String::new()
}

pub(super) fn is_harness_call(name: &str) -> bool {
    let raw = name.trim();
    let tail = raw.rsplit("__").next().unwrap_or(raw);
    let tail = tail.rsplit(':').next().unwrap_or(tail);
    let base = crate::gates::normalize_tool_name(tail);
    base == "harness_call"
        || base
            .strip_suffix("harness_call")
            .is_some_and(|p| p.ends_with('_') || p.ends_with(':') || p.ends_with('/'))
}

pub(super) fn is_measure_or_mcp_wrapper(raw_name: &str) -> bool {
    let raw = raw_name.trim();
    let tail = raw.rsplit("__").next().unwrap_or(raw);
    let tail = tail.rsplit(':').next().unwrap_or(tail);
    let low = crate::gates::normalize_tool_name(tail);
    let bare = low.strip_prefix("mcp_mem_harness_").unwrap_or(&low);
    mh_core::is_lead_only_tool(raw_name)
        || mh_core::is_lead_only_tool(bare)
        || bare == "harness_measure"
        || matches!(
            bare,
            "bilanx_run" | "bilanx_replay" | "praxis_oracle" | "harness_verify_diff"
        )
        || is_harness_call(raw_name)
        || is_harness_call(&low)
        || bare == "call_mcp_tool"
        || low.ends_with("_call_mcp_tool")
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
                    let edit = brief
                        .edit_tools
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(name) || t.eq_ignore_ascii_case(&mapped));
                    let is_shell = SHELL_TOOLS
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(name) || t.eq_ignore_ascii_case(&mapped));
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
                            .and_then(Value::as_object)
                            .and_then(|pairs| {
                                pairs.iter().find_map(|(k, val)| {
                                    let low = crate::gates::normalize_tool_name(k);
                                    matches!(
                                        low.as_str(),
                                        "commandline" | "command_line" | "command" | "cmd"
                                    )
                                    .then(|| val.as_str())
                                    .flatten()
                                })
                            })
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
