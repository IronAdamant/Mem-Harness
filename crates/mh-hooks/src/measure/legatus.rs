//! Ingest `Legatus` `runs.jsonl` telemetry alongside `_harness/runs.jsonl`
//! for `mem-harness measure` and `harness_measure` (`C1-E2E-6`, `C1-CB-4`).

use super::RunRecord;
use mh_core::storage::{self, Kind};
use mh_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Candidate paths where `Legatus` may have written `runs.jsonl`:
/// 1. `$LEGATUS_RUNS_FILE`
/// 2. `$LEGATUS_DIR/runs.jsonl`
/// 3. `<data_dir>/<proj>/legatus/runs.jsonl`
/// 4. `<repo>/.legatus/runs.jsonl`
pub fn legatus_runs_candidates(project: &Path) -> Vec<PathBuf> {
    let mut raw: Vec<PathBuf> = Vec::new();
    if let Ok(p) = std::env::var("LEGATUS_RUNS_FILE") {
        let t = p.trim();
        if !t.is_empty() {
            raw.push(PathBuf::from(t));
        }
    }
    if let Ok(d) = std::env::var("LEGATUS_DIR") {
        let t = d.trim();
        if !t.is_empty() {
            raw.push(PathBuf::from(t).join("runs.jsonl"));
        }
    }
    if let Some(dir) = storage::store_dir(Kind::Data, project, "legatus") {
        raw.push(dir.join("runs.jsonl"));
    }
    raw.push(project.join(".legatus").join("runs.jsonl"));

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::new();
    for p in raw {
        if !p.is_file() {
            continue;
        }
        let key = mh_core::project::canonical(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            out.push(p);
        }
    }
    out
}

/// Convert one `Legatus` `runs.jsonl` entry into a [`RunRecord`].
pub fn parse_legatus_record(v: &Value) -> Option<RunRecord> {
    let s = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
    let run_id = s("run_id");
    if run_id.is_empty() {
        return None;
    }
    let session_id = {
        let sid = s("session_id");
        if sid.is_empty() {
            run_id.clone()
        } else {
            sid
        }
    };
    let role = {
        let r = s("role");
        if r.is_empty() {
            "legatus".to_string()
        } else {
            r
        }
    };
    let host = s("effective_host");
    let model = s("effective_model");
    let lane = match (host.is_empty(), model.is_empty()) {
        (false, false) => format!("legatus:{host}/{model}"),
        (false, true) => format!("legatus:{host}"),
        (true, false) => format!("legatus:{model}"),
        (true, true) => format!("legatus:{role}"),
    };
    let status = s("status");
    let succeeded = matches!(
        status.to_ascii_lowercase().as_str(),
        "succeeded" | "completed" | "ok" | "pass"
    );
    let wall_ms = n("wall_ms");
    let wall_secs = wall_ms / 1000;
    let ended_at = n("timestamp_unix_ms") / 1000;
    let started_at = ended_at.saturating_sub(wall_secs);
    let mut backend_calls = BTreeMap::new();
    backend_calls.insert("legatus".to_string(), 1);
    let resumable = v
        .get("resumable")
        .and_then(Value::as_bool)
        .unwrap_or(succeeded);
    Some(RunRecord {
        session_id,
        agent_id: run_id.clone(),
        conversation_id: String::new(),
        agent_name: format!("legatus-{role}-{run_id}"),
        agent_type: role,
        lane,
        wave_id: s("wave_id"),
        generation: n("generation") as u32,
        surgical_round: 0,
        outcome: if status.is_empty() {
            if succeeded {
                "succeeded".into()
            } else {
                "failed".into()
            }
        } else {
            status
        },
        resumable,
        resume_block_reason: if resumable {
            String::new()
        } else {
            "legatus run marked non-resumable".into()
        },
        allowlist_role: String::new(),
        started_at,
        ended_at,
        wall_secs,
        end_state: if succeeded {
            "handed back".into()
        } else {
            "stopped".into()
        },
        turns: n("turns").max(1),
        tokens: n("tokens"),
        backend_calls,
    })
}

/// Load all valid `Legatus` run records across all candidate locations for `project`.
pub fn load_legatus_runs(project: &Path) -> Vec<RunRecord> {
    let mut out = Vec::new();
    for path in legatus_runs_candidates(project) {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if let Ok(v) = mh_json::parse(line) {
                if let Some(rec) = parse_legatus_record(&v) {
                    out.push(rec);
                }
            }
        }
    }
    out
}
