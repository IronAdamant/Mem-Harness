//! `mem-harness measure` CLI and `harness_measure` native MCP tool.

use mh_core::{inbox, project};
use mh_hooks::measure::{self, Filter};
use mh_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn build_filter(
    since: Option<&str>,
    lane: Option<&str>,
    agent_type: Option<&str>,
) -> Result<Filter, String> {
    let since_ts = match since {
        Some(s) => Some(measure::parse_since(s, now_secs())?),
        None => None,
    };
    Ok(Filter {
        since: since_ts,
        lane: lane.map(str::to_string),
        agent_type: agent_type.map(str::to_string),
    })
}

/// Returns `Some(reason)` when environment variables indicate a sub-agent
/// rather than the lead or a user at a terminal (case-insensitive for Windows).
#[cfg(test)]
pub fn subagent_env_refusal_in<'a, I>(vars: I) -> Option<String>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    mh_core::is_subagent_env_in(vars).then(|| {
        "mem-harness measure is for the lead only and does not show a sub-agent figures about itself.".into()
    })
}

fn check_not_subagent_env() -> Result<(), String> {
    if mh_core::is_subagent_env() {
        return Err(
            "mem-harness measure is for the lead only and does not show a sub-agent figures about itself.".into(),
        );
    }
    Ok(())
}

pub fn cmd_measure(rest: &[String]) -> Result<(), String> {
    check_not_subagent_env()?;
    let mut json = false;
    let mut since: Option<String> = None;
    let mut lane: Option<String> = None;
    let mut agent_type: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let take_val = |flag: &str, idx: usize| -> Result<String, String> {
            rest.get(idx + 1)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match rest[i].as_str() {
            "--json" => {
                json = true;
                i += 1;
            }
            "--since" => {
                since = Some(take_val("--since", i)?);
                i += 2;
            }
            "--lane" => {
                lane = Some(take_val("--lane", i)?);
                i += 2;
            }
            "--agent-type" => {
                agent_type = Some(take_val("--agent-type", i)?);
                i += 2;
            }
            other => {
                return Err(format!(
                    "unknown argument {other:?}; usage: mem-harness measure [--since TIME] [--lane TEXT] [--agent-type TEXT] [--json]"
                ))
            }
        }
    }
    let filter = build_filter(since.as_deref(), lane.as_deref(), agent_type.as_deref())?;
    let root = project::root()?;
    let harness = inbox::harness_dir(&root)
        .ok_or("no home folder to read measurement store from; set HOME or MEM_HARNESS_DATA_DIR")?;
    let runs = measure::load_all_runs(&harness, &root);
    let report = measure::summarize(&runs, &filter);
    if json {
        println!("{}", report.to_value().to_json());
    } else {
        print!("{}", report.to_text());
    }
    Ok(())
}

/// Build the `harness_measure` native MCP tool (lead-only: never shows a
/// sub-agent token figures about itself). Accepts per-call `project_root` and
/// refuses `$HOME`, system dirs, external non-git dirs, and omitted
/// `project_root` when launched outside a repository (`root == None`).
pub fn native_tool(root: Option<&Path>) -> mh_proxy::NativeTool {
    let root_buf = root.map(Path::to_path_buf);
    let str_prop = |desc: &str| {
        Value::obj(vec![
            ("type", Value::str("string")),
            ("description", Value::str(desc)),
        ])
    };
    let schema = Value::obj(vec![
        ("type", Value::str("object")),
        (
            "properties",
            Value::obj(vec![
                (
                    "since",
                    str_prop(
                        "Only include runs ended at or after this time (e.g. \"24h\", \"7d\", \"2026-12-17\", or Unix seconds).",
                    ),
                ),
                (
                    "lane",
                    str_prop("Filter to runs whose lane (worktree or description) contains this text."),
                ),
                (
                    "agent_type",
                    str_prop("Filter to runs of this sub-agent kind (e.g. \"builder\", \"reviewer\")."),
                ),
                (
                    "format",
                    str_prop("Output format: \"json\" (default) or \"text\" (compact table)."),
                ),
                (
                    "project_root",
                    str_prop("Target git repository/worktree root (refuses $HOME, system dirs, and external non-git dirs)."),
                ),
            ]),
        ),
        ("required", Value::Array(vec![])),
        ("additionalProperties", Value::Bool(false)),
    ]);
    mh_proxy::NativeTool {
        def: Value::obj(vec![
            ("name", Value::str("harness_measure")),
            (
                "description",
                Value::str(
                    "Lead-only measurement of sub-agent runs (never call from a sub-agent about itself): tokens, turns, wall time, backend calls, end states, and a median table comparing runs with vs without each backend. Params: since?, lane?, agent_type?, format?, project_root?.",
                ),
            ),
            ("inputSchema", schema),
            (
                "annotations",
                Value::obj(vec![("readOnlyHint", Value::Bool(true))]),
            ),
        ]),
        run: Arc::new(move |args: Value| {
            // Never return token figures to a sub-agent about itself.
            if check_not_subagent_env().is_err() || args_mark_subagent(&args) {
                return Err(
                    "harness_measure is for the lead only and does not show a sub-agent figures about itself.".into(),
                );
            }
            let route = mh_proxy::resolve_required_route(
                &args,
                root_buf.as_deref(),
                project::allow_home_root_env(),
                true,
            )?;
            let target_root = route.project_root.ok_or_else(|| {
                "harness_measure requires a non-$HOME `project_root` (proxy started outside a repository)".to_string()
            })?;
            let filter = build_filter(
                opt_str(&args, "since"),
                opt_str(&args, "lane"),
                opt_str(&args, "agent_type"),
            )?;
            let runs = inbox::harness_dir(&target_root)
                .map(|h| measure::load_all_runs(&h, &target_root))
                .unwrap_or_default();
            let report = measure::summarize(&runs, &filter);
            let text = if opt_str(&args, "format") == Some("text") {
                report.to_text()
            } else {
                report.to_value().to_json()
            };
            Ok(Value::obj(vec![(
                "content",
                Value::Array(vec![Value::obj(vec![
                    ("type", Value::str("text")),
                    ("text", Value::str(text)),
                ])]),
            )]))
        }),
    }
}

fn args_mark_subagent(args: &Value) -> bool {
    if args.get("is_subagent").and_then(Value::as_bool) == Some(true)
        || args.get("isSubagent").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    for key in [
        "caller_role",
        "agent_role",
        "callerRole",
        "agentRole",
        "subagent_id",
        "subagentId",
    ] {
        if let Some(s) = args.get(key).and_then(Value::as_str) {
            let low = s.trim().to_ascii_lowercase();
            if !low.is_empty()
                && !matches!(
                    low.as_str(),
                    "main" | "lead" | "coordinator" | "operator" | "human"
                )
            {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_env_is_refused_case_insensitively() {
        assert!(subagent_env_refusal_in([("MEM_HARNESS_AGENT_ID", "sub1")]).is_some());
        assert!(subagent_env_refusal_in([("mem_harness_agent_id", "builder-a1")]).is_some());
        assert!(subagent_env_refusal_in([("claude_code_subagent", "1")]).is_some());
        assert!(subagent_env_refusal_in([("MEM_HARNESS_AGENT_ID", "main")]).is_none());
        assert!(subagent_env_refusal_in([("HOME", "/home/alice")]).is_none());
    }
}
