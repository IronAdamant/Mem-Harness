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

const SUBAGENT_ENV_KEYS: &[&str] = &[
    "MEM_HARNESS_AGENT_ID",
    "CLAUDE_CODE_SUBAGENT",
    "CLAUDE_SUBAGENT",
    "AGY_SUBAGENT_ID",
    "SUBAGENT_ID",
];

/// Returns `Some(reason)` when environment variables indicate a sub-agent
/// rather than the lead or a user at a terminal (case-insensitive for Windows).
pub fn subagent_env_refusal_in<'a, I>(vars: I) -> Option<String>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    for (k, v) in vars {
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        let upper = k.to_ascii_uppercase();
        if SUBAGENT_ENV_KEYS.contains(&upper.as_str()) {
            let low = val.to_ascii_lowercase();
            if upper == "MEM_HARNESS_AGENT_ID"
                && matches!(low.as_str(), "main" | "lead" | "coordinator")
            {
                continue;
            }
            return Some(
                "mem-harness measure is for the lead only and does not show a sub-agent figures about itself.".into(),
            );
        }
    }
    None
}

fn check_not_subagent_env() -> Result<(), String> {
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    if let Some(why) = subagent_env_refusal_in(pairs) {
        return Err(why);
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
    let runs = measure::load_runs(&harness);
    let report = measure::summarize(&runs, &filter);
    if json {
        println!("{}", report.to_value().to_json());
    } else {
        print!("{}", report.to_text());
    }
    Ok(())
}

/// Build the `harness_measure` native MCP tool (lead-only: never shows a
/// sub-agent token figures about itself).
pub fn native_tool(root: &Path) -> mh_proxy::NativeTool {
    let root_buf = root.to_path_buf();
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
                    "Lead-only measurement of sub-agent runs (never call from a sub-agent about itself): tokens, turns, wall time, backend calls, end states, and a median table comparing runs with vs without each backend.",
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
            if check_not_subagent_env().is_err() {
                return Err(
                    "harness_measure is for the lead only and does not show a sub-agent figures about itself.".into(),
                );
            }
            let filter = build_filter(
                opt_str(&args, "since"),
                opt_str(&args, "lane"),
                opt_str(&args, "agent_type"),
            )?;
            let runs = inbox::harness_dir(&root_buf)
                .map(|h| measure::load_runs(&h))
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
