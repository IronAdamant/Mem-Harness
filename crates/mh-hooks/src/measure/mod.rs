//! Sub-agent run measurement (`mem-harness measure` and `harness_measure`).
//!
//! Records per-subagent runs locally in `<harness>/runs.jsonl` (nothing leaves
//! the machine): tokens (from transcript usage records), turns, wall time,
//! tool calls per backend, lane, and end state (running, paused, handed back,
//! stopped). Summarizes by agent kind comparing runs with vs without each
//! backend, with an explicit disclaimer that this is observational data.
//! Never surfaced to a sub-agent about itself.

pub mod report;
pub use report::{summarize, BackendRow, Filter, Report};

use crate::context::usages;
use mh_core::Config;
use mh_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

/// File inside the project's harness folder holding one JSON object per run event.
pub const RUNS_FILE: &str = "runs.jsonl";

/// Plain-language disclaimer printed in every report.
pub const DISCLAIMER: &str = "Observation only, not a controlled experiment: runs differ in their tasks and sizes; check the counts before drawing conclusions.";

/// One recorded sub-agent run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunRecord {
    pub session_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub agent_type: String,
    pub lane: String,
    pub started_at: u64,
    pub ended_at: u64,
    pub wall_secs: u64,
    pub end_state: String,
    pub turns: u64,
    pub tokens: u64,
    pub backend_calls: BTreeMap<String, u64>,
}

impl RunRecord {
    pub fn to_value(&self) -> Value {
        let calls: Vec<(&str, Value)> = self
            .backend_calls
            .iter()
            .map(|(k, v)| (k.as_str(), Value::int(*v as i64)))
            .collect();
        Value::obj(vec![
            ("session_id", Value::str(self.session_id.clone())),
            ("agent_id", Value::str(self.agent_id.clone())),
            ("agent_name", Value::str(self.agent_name.clone())),
            ("agent_type", Value::str(self.agent_type.clone())),
            ("lane", Value::str(self.lane.clone())),
            ("started_at", Value::int(self.started_at as i64)),
            ("ended_at", Value::int(self.ended_at as i64)),
            ("wall_secs", Value::int(self.wall_secs as i64)),
            ("end_state", Value::str(self.end_state.clone())),
            ("turns", Value::int(self.turns as i64)),
            ("tokens", Value::int(self.tokens as i64)),
            ("backend_calls", Value::obj(calls)),
        ])
    }

    pub fn from_value(v: &Value) -> Option<RunRecord> {
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
        let agent_id = s("agent_id");
        if agent_id.is_empty() {
            return None;
        }
        let mut backend_calls = BTreeMap::new();
        if let Some(obj) = v.get("backend_calls").and_then(Value::as_object) {
            for (k, val) in obj {
                if let Some(c) = val.as_i64().filter(|c| *c > 0) {
                    backend_calls.insert(k.clone(), c as u64);
                }
            }
        }
        Some(RunRecord {
            session_id: s("session_id"),
            agent_id,
            agent_name: s("agent_name"),
            agent_type: s("agent_type"),
            lane: s("lane"),
            started_at: n("started_at"),
            ended_at: n("ended_at"),
            wall_secs: n("wall_secs"),
            end_state: s("end_state"),
            turns: n("turns"),
            tokens: n("tokens"),
            backend_calls,
        })
    }
}

/// Metrics extracted from a sub-agent's JSONL transcript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TranscriptMetrics {
    pub turns: u64,
    pub tokens: u64,
    pub backend_calls: BTreeMap<String, u64>,
}

fn backend_of_tool<'a>(name: &str, backends: &'a [&str]) -> Option<&'a str> {
    let bare = name.trim();
    let bare = bare.rsplit("__").next().unwrap_or(bare);
    let bare = bare.rsplit(':').next().unwrap_or(bare);
    let bare = bare
        .strip_prefix("mcp_mem-harness_")
        .or_else(|| bare.strip_prefix("mcp_mem_harness_"))
        .unwrap_or(bare);
    backends
        .iter()
        .copied()
        .filter(|b| bare.starts_with(&format!("{b}_")))
        .max_by_key(|b| b.len())
}

/// Parse turns, total tokens, and per-backend tool call counts from a
/// Claude Code or AGY JSONL transcript.
pub fn extract_transcript_metrics(raw: &str, backends: &[&str]) -> TranscriptMetrics {
    let u = usages(raw);
    let turns = u.len() as u64;
    let tokens: u64 = u
        .iter()
        .map(|x| {
            x.input
                .saturating_add(x.output)
                .saturating_add(x.cache_read)
                .saturating_add(x.cache_write)
        })
        .sum();
    let mut backend_calls: BTreeMap<String, u64> = BTreeMap::new();
    let mut count_call = |raw_name: &str, args: Option<&Value>| {
        let effective = if raw_name.ends_with("harness_call") || raw_name == "call_mcp_tool" {
            args.and_then(|i| i.get("tool").or_else(|| i.get("ToolName")))
                .and_then(Value::as_str)
                .map(|s| s.trim().trim_matches('"'))
                .unwrap_or(raw_name)
        } else {
            raw_name
        };
        if let Some(b) = backend_of_tool(effective, backends) {
            *backend_calls.entry(b.to_string()).or_insert(0) += 1;
        }
    };
    for line in raw.lines() {
        if !line.contains("tool_use") && !line.contains("toolCall") && !line.contains("tool_calls")
        {
            continue;
        }
        let Ok(v) = mh_json::parse(line.trim()) else {
            continue;
        };
        // Claude Code format: message.content[].type == "tool_use"
        if let Some(arr) = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        {
            for item in arr {
                if item.get("type").and_then(Value::as_str) != Some("tool_use") {
                    continue;
                }
                let raw_name = item.get("name").and_then(Value::as_str).unwrap_or("");
                count_call(raw_name, item.get("input"));
            }
        }
        // AGY format: PLANNER_RESPONSE.tool_calls[] ({name, args})
        if let Some(arr) = v.get("tool_calls").and_then(Value::as_array) {
            for item in arr {
                let raw_name = item.get("name").and_then(Value::as_str).unwrap_or("");
                count_call(raw_name, item.get("args").or_else(|| item.get("input")));
            }
        }
    }
    TranscriptMetrics {
        turns,
        tokens,
        backend_calls,
    }
}

pub fn runs_path(harness: &Path) -> PathBuf {
    harness.join(RUNS_FILE)
}

/// Append one run record to `<harness>/runs.jsonl`.
pub fn record_run(harness: &Path, rec: &RunRecord) {
    if std::fs::create_dir_all(harness).is_err() {
        return;
    }
    let path = runs_path(harness);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{}", rec.to_value().to_json());
    }
}

/// Record a sub-agent's completed, paused, or stopped run from hook payload & transcript.
pub fn record_from_hook(
    cfg: &Config,
    project: &Path,
    harness: Option<&Path>,
    v: &Value,
    started: Option<u64>,
    now: u64,
    end_state: &str,
) {
    let Some(h) = harness else { return };
    let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim();
    let session = field("session_id");
    let id = field("agent_id");
    if id.is_empty() {
        return;
    }
    let kind = field("agent_type");
    // Skip host summary agents (compaction summaries / session recaps have no type).
    if kind.is_empty() {
        return;
    }
    let who = crate::handback::Who::of(v);
    let agent_name = who
        .as_ref()
        .map(|w| w.name.clone())
        .unwrap_or_else(|| mh_core::identity::subagent_name(kind, id));
    let cwd = field("cwd");
    let lane = if !cwd.is_empty() && !crate::verdict::same_path(Path::new(cwd), project) {
        crate::verdict::show_path(Path::new(cwd))
    } else if let Some(desc) = who
        .as_ref()
        .map(|w| w.desc.as_str())
        .filter(|d| !d.is_empty())
    {
        desc.to_string()
    } else {
        agent_name.clone()
    };
    let backends: Vec<&str> = cfg.backends.iter().map(|b| b.name.as_str()).collect();
    let metrics = crate::context::record_of(v)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|raw| extract_transcript_metrics(&raw, &backends))
        .unwrap_or_default();
    let started_at = started.unwrap_or(now);
    let wall_secs = now.saturating_sub(started_at);
    let rec = RunRecord {
        session_id: session.to_string(),
        agent_id: id.to_string(),
        agent_name,
        agent_type: kind.to_string(),
        lane,
        started_at,
        ended_at: now,
        wall_secs,
        end_state: end_state.to_string(),
        turns: metrics.turns,
        tokens: metrics.tokens,
        backend_calls: metrics.backend_calls,
    };
    record_run(h, &rec);
}

/// Load deduplicated run records from `<harness>/runs.jsonl` (latest entry per
/// `(session_id, agent_id)` wins so SubagentHandback + SubagentStop count once).
pub fn load_runs(harness: &Path) -> Vec<RunRecord> {
    let Ok(text) = std::fs::read_to_string(runs_path(harness)) else {
        return Vec::new();
    };
    let mut by_key: BTreeMap<(String, String), RunRecord> = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Ok(v) = mh_json::parse(line) {
            if let Some(rec) = RunRecord::from_value(&v) {
                by_key.insert((rec.session_id.clone(), rec.agent_id.clone()), rec);
            }
        }
    }
    let mut out: Vec<RunRecord> = by_key.into_values().collect();
    out.sort_by_key(|r| (r.ended_at, r.agent_id.clone()));
    out
}

/// Parse `--since`: Unix seconds, relative duration (`30m`, `24h`, `7d`), or
/// ISO-8601 UTC (`YYYY-MM-DD` or `YYYY-MM-DDTHH:MM:SSZ`).
pub fn parse_since(spec: &str, now: u64) -> Result<u64, String> {
    let s = spec.trim();
    if s.is_empty() {
        return Err("empty --since value".into());
    }
    if let Ok(secs) = s.parse::<u64>() {
        return Ok(secs);
    }
    let lower = s.to_ascii_lowercase();
    if let Some((num, mult)) = lower
        .strip_suffix('d')
        .map(|n| (n, 86_400u64))
        .or_else(|| lower.strip_suffix('h').map(|n| (n, 3_600u64)))
        .or_else(|| lower.strip_suffix('m').map(|n| (n, 60u64)))
        .or_else(|| lower.strip_suffix('s').map(|n| (n, 1u64)))
    {
        if let Ok(v) = num.parse::<u64>() {
            return Ok(now.saturating_sub(v.saturating_mul(mult)));
        }
    }
    if let Some(ts) = parse_iso_utc(s) {
        return Ok(ts);
    }
    Err(format!(
        "invalid --since {spec:?}: use a duration (24h, 7d), Unix seconds, or ISO-8601 UTC (2026-12-17 or 2026-12-17T00:00:00Z)"
    ))
}

fn parse_iso_utc(s: &str) -> Option<u64> {
    let (date, time) = match s.split_once('T').or_else(|| s.split_once(' ')) {
        Some((d, t)) => (d, t.trim_end_matches('Z')),
        None => (s, "00:00:00"),
    };
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let m: u32 = dp.next()?.parse().ok()?;
    let d: u32 = dp.next()?.parse().ok()?;
    if dp.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut tp = time.split(':');
    let hh: u64 = tp.next()?.parse().ok()?;
    let mm: u64 = tp.next().unwrap_or("0").parse().ok()?;
    let ss: u64 = tp
        .next()
        .unwrap_or("0")
        .split('.')
        .next()
        .unwrap_or("0")
        .parse()
        .ok()?;
    if hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = y_adj.div_euclid(400);
    let yoe = (y_adj - era * 400) as u64;
    let m_adj = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + hh * 3600 + mm * 60 + ss)
}
