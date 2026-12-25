//! Filtering, median comparison table, and JSON/text rendering for `measure`.

use super::{RunRecord, DISCLAIMER};
use mh_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub since: Option<u64>,
    pub lane: Option<String>,
    pub agent_type: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendRow {
    pub agent_type: String,
    pub backend: String,
    pub with_count: usize,
    pub with_median_tokens: u64,
    pub with_median_turns: u64,
    pub without_count: usize,
    pub without_median_tokens: u64,
    pub without_median_turns: u64,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub total_recorded: usize,
    pub runs: Vec<RunRecord>,
    pub by_backend: Vec<BackendRow>,
    pub why_empty: Option<String>,
}

fn median(mut vals: Vec<u64>) -> u64 {
    if vals.is_empty() {
        return 0;
    }
    vals.sort_unstable();
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        vals[mid]
    } else {
        (vals[mid - 1] + vals[mid]) / 2
    }
}

/// Filter runs and compute the per-agent-type with-vs-without backend median table.
pub fn summarize(all: &[RunRecord], filter: &Filter) -> Report {
    let lane_q = filter.lane.as_deref().map(str::to_ascii_lowercase);
    let type_q = filter.agent_type.as_deref().map(str::to_ascii_lowercase);
    let runs: Vec<RunRecord> = all
        .iter()
        .filter(|r| filter.since.is_none_or(|s| r.ended_at >= s))
        .filter(|r| {
            lane_q.as_deref().is_none_or(|q| {
                r.lane.to_ascii_lowercase().contains(q)
                    || r.agent_name.to_ascii_lowercase().contains(q)
            })
        })
        .filter(|r| {
            type_q
                .as_deref()
                .is_none_or(|q| r.agent_type.to_ascii_lowercase() == q)
        })
        .cloned()
        .collect();

    let mut by_type: BTreeMap<String, Vec<&RunRecord>> = BTreeMap::new();
    for r in &runs {
        let k = if r.agent_type.is_empty() {
            "unknown".to_string()
        } else {
            r.agent_type.clone()
        };
        by_type.entry(k).or_default().push(r);
    }

    let mut by_backend = Vec::new();
    for (agent_type, group) in &by_type {
        let mut backends: Vec<String> = group
            .iter()
            .flat_map(|r| r.backend_calls.keys().cloned())
            .collect();
        backends.sort();
        backends.dedup();
        for b in backends {
            let (with, without): (Vec<&&RunRecord>, Vec<&&RunRecord>) = group
                .iter()
                .partition(|r| r.backend_calls.get(&b).copied().unwrap_or(0) > 0);
            by_backend.push(BackendRow {
                agent_type: agent_type.clone(),
                backend: b,
                with_count: with.len(),
                with_median_tokens: median(with.iter().map(|r| r.tokens).collect()),
                with_median_turns: median(with.iter().map(|r| r.turns).collect()),
                without_count: without.len(),
                without_median_tokens: median(without.iter().map(|r| r.tokens).collect()),
                without_median_turns: median(without.iter().map(|r| r.turns).collect()),
            });
        }
    }

    let why_empty = if runs.is_empty() {
        if all.is_empty() {
            Some("Read runs.jsonl (0 sub-agent runs recorded yet); sub-agent runs are recorded automatically at SubagentStop and SubagentHandback.".into())
        } else {
            Some(format!(
                "Read runs.jsonl ({} recorded runs), but filters removed all of them; call mem-harness measure (or harness_measure) without filters to see all runs.",
                all.len()
            ))
        }
    } else {
        None
    };

    Report {
        total_recorded: all.len(),
        runs,
        by_backend,
        why_empty,
    }
}

impl Report {
    pub fn to_value(&self) -> Value {
        let mut out = Value::obj(vec![
            ("note", Value::str(DISCLAIMER)),
            ("total_recorded", Value::int(self.total_recorded as i64)),
            ("matched", Value::int(self.runs.len() as i64)),
            (
                "runs",
                Value::Array(self.runs.iter().map(RunRecord::to_value).collect()),
            ),
            (
                "by_agent_type_and_backend",
                Value::Array(
                    self.by_backend
                        .iter()
                        .map(|row| {
                            Value::obj(vec![
                                ("agent_type", Value::str(row.agent_type.clone())),
                                ("backend", Value::str(row.backend.clone())),
                                ("with_count", Value::int(row.with_count as i64)),
                                (
                                    "with_median_tokens",
                                    Value::int(row.with_median_tokens as i64),
                                ),
                                (
                                    "with_median_turns",
                                    Value::int(row.with_median_turns as i64),
                                ),
                                ("without_count", Value::int(row.without_count as i64)),
                                (
                                    "without_median_tokens",
                                    Value::int(row.without_median_tokens as i64),
                                ),
                                (
                                    "without_median_turns",
                                    Value::int(row.without_median_turns as i64),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
        ]);
        if let Some(why) = &self.why_empty {
            out.set("why_empty", Value::str(why.clone()));
        }
        out
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        if let Some(why) = &self.why_empty {
            out.push_str(why);
            out.push('\n');
            return out;
        }
        out.push_str(&format!("Sub-agent runs ({} matched):\n", self.runs.len()));
        out.push_str("  lane | type | state | turns | tokens | wall_s | backends\n");
        for r in &self.runs {
            let bs = if r.backend_calls.is_empty() {
                "-".to_string()
            } else {
                r.backend_calls
                    .iter()
                    .map(|(k, v)| format!("{k}:{v}"))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            out.push_str(&format!(
                "  {} | {} | {} | {} | {} | {} | {}\n",
                r.lane, r.agent_type, r.end_state, r.turns, r.tokens, r.wall_secs, bs
            ));
        }
        if !self.by_backend.is_empty() {
            out.push_str("\nBy agent kind (with backend vs without):\n");
            out.push_str(
                "  type | backend | with(n, med_tok, med_turns) | without(n, med_tok, med_turns)\n",
            );
            for row in &self.by_backend {
                out.push_str(&format!(
                    "  {} | {} | {} ({}, {}) | {} ({}, {})\n",
                    row.agent_type,
                    row.backend,
                    row.with_count,
                    row.with_median_tokens,
                    row.with_median_turns,
                    row.without_count,
                    row.without_median_tokens,
                    row.without_median_turns,
                ));
            }
        }
        out.push('\n');
        out.push_str(DISCLAIMER);
        out.push('\n');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::{extract_transcript_metrics, load_runs, parse_since, record_run};
    use super::*;

    fn sample_transcript(backend_tool: Option<&str>, turns: usize, tok_per_turn: u64) -> String {
        let mut lines = Vec::new();
        for i in 0..turns {
            let tool_block = match (i, backend_tool) {
                (0, Some(t)) => format!(
                    r#"{{"type":"tool_use","id":"tu1","name":"mcp__mem-harness__{t}","input":{{}}}}"#
                ),
                _ => r#"{"type":"text","text":"ok"}"#.to_string(),
            };
            lines.push(format!(
                r#"{{"type":"assistant","requestId":"r{i}","timestamp":"2026-12-17T08:00:00Z","message":{{"model":"m","id":"m{i}","content":[{tool_block}],"usage":{{"input_tokens":{tok_per_turn},"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":100}}}}}}"#
            ));
        }
        lines.join("\n")
    }

    #[test]
    fn extracts_tokens_turns_and_backend_calls_and_computes_medians() {
        let dir = std::env::temp_dir().join(format!("mh-measure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let backends = ["stele", "relatum", "chisel"];

        let t1 = sample_transcript(Some("stele_find_references"), 4, 1000);
        let m1 = extract_transcript_metrics(&t1, &backends);
        assert_eq!(m1.turns, 4);
        assert_eq!(m1.tokens, 4400);
        assert_eq!(m1.backend_calls.get("stele"), Some(&1));

        let t2 = sample_transcript(None, 8, 2000);
        let m2 = extract_transcript_metrics(&t2, &backends);
        assert_eq!(m2.turns, 8);
        assert_eq!(m2.tokens, 16_800);
        assert!(m2.backend_calls.is_empty());

        for (id, lane, m, ended) in [
            ("a1", "lane-alpha", m1.clone(), 1_700_000_100),
            ("a2", "lane-beta", m2.clone(), 1_700_000_200),
            ("a3", "lane-alpha", m1, 1_700_000_300),
        ] {
            record_run(
                &dir,
                &RunRecord {
                    session_id: "s1".into(),
                    agent_id: id.into(),
                    agent_name: format!("builder-{id}"),
                    agent_type: "builder".into(),
                    lane: lane.into(),
                    started_at: ended - 60,
                    ended_at: ended,
                    wall_secs: 60,
                    end_state: "handed back".into(),
                    turns: m.turns,
                    tokens: m.tokens,
                    backend_calls: m.backend_calls,
                    ..Default::default()
                },
            );
        }

        let all = load_runs(&dir);
        assert_eq!(all.len(), 3);
        let rep = summarize(&all, &Filter::default());
        assert_eq!(rep.by_backend.len(), 1);
        let row = &rep.by_backend[0];
        assert_eq!(row.agent_type, "builder");
        assert_eq!(row.backend, "stele");
        assert_eq!(
            (
                row.with_count,
                row.with_median_tokens,
                row.with_median_turns
            ),
            (2, 4400, 4)
        );
        assert_eq!(
            (
                row.without_count,
                row.without_median_tokens,
                row.without_median_turns
            ),
            (1, 16_800, 8)
        );
        let text = rep.to_text();
        assert!(
            text.contains("Observation only, not a controlled experiment"),
            "{text}"
        );

        let filtered = summarize(
            &all,
            &Filter {
                lane: Some("alpha".into()),
                ..Default::default()
            },
        );
        assert_eq!(filtered.runs.len(), 2);
        let empty = summarize(
            &all,
            &Filter {
                agent_type: Some("nonexistent".into()),
                ..Default::default()
            },
        );
        assert!(empty
            .why_empty
            .as_deref()
            .unwrap()
            .contains("3 recorded runs"));
        assert_eq!(parse_since("24h", 100_000).unwrap(), 100_000 - 86_400);
        assert!(parse_since("2026-12-17", 100_000).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extracts_backend_calls_from_agy_planner_response_tool_calls() {
        let backends = ["stele", "chisel", "relatum", "wikifier"];
        let agy_raw = r#"{"type":"PLANNER_RESPONSE","step_index":1,"created_at":"2026-12-17T08:00:00Z","model":"gemini","input_tokens":20000,"output_tokens":500,"cache_read_tokens":5000,"tool_calls":[{"name":"mcp__mem-harness__stele_find_references","args":{"symbol":"foo"}},{"name":"mcp__mem-harness__harness_call","args":{"tool":"chisel_diff_impact","arguments":{}}},{"name":"call_mcp_tool","args":{"ToolName":"harness_call","Arguments":{"tool":"relatum_get","arguments":{}}}},{"name":"call_mcp_tool","args":{"tool_name":"wikifier_get_dependents","arguments":{}}}]}"#;
        let m = extract_transcript_metrics(agy_raw, &backends);
        assert_eq!(m.turns, 1);
        assert_eq!(m.tokens, 25_500);
        assert_eq!(m.backend_calls.get("stele"), Some(&1));
        assert_eq!(m.backend_calls.get("chisel"), Some(&1));
        assert_eq!(m.backend_calls.get("relatum"), Some(&1));
        assert_eq!(m.backend_calls.get("wikifier"), Some(&1));
    }
}
