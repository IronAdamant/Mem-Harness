//! Jobs a backend answered early (contract C6): how to see one in a
//! reply, and the table of jobs the proxy is waiting on. The waiting
//! itself (one thread per job, calling the backend's `job_status`) is in
//! `server.rs`; a finished job becomes an `mh_core::inbox` record.

use mh_backend::CancelToken;
use mh_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

/// Strip an outer `<stored-data>...</stored-data>` fence emitted by backends
/// using `velum::mcp::ToolResult::ok_fenced` (e.g. `stele`, `atlas`, `praxis`,
/// `mnema`, `limes`) so facade and job parsers can read their structured JSON body.
fn unwrap_stored_data(raw: &str) -> &str {
    let t = raw.trim();
    if let Some(inner) = t
        .strip_prefix("<stored-data>")
        .and_then(|rest| rest.strip_suffix("</stored-data>"))
    {
        return inner.trim();
    }
    if let Some(open) = t.find("<stored-data>") {
        let after = &t[open + "<stored-data>".len()..];
        if let Some(close) = after.rfind("</stored-data>") {
            return after[..close].trim();
        }
    }
    t
}

/// The JSON a tool result carries: `structuredContent` when it is an object or
/// array, else the first text item (plain or `<stored-data>` fenced) that
/// parses as a JSON object or JSON array (`C1-E2E-8`, e.g. `stele_search`).
pub fn payload(result: &Value) -> Option<Value> {
    if let Some(sc) = result
        .get("structuredContent")
        .filter(|v| v.as_object().is_some() || v.as_array().is_some())
    {
        return Some(sc.clone());
    }
    result
        .get("content")?
        .as_array()?
        .iter()
        .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
        .find_map(|c| {
            let v = mh_json::parse(unwrap_stored_data(c.get("text")?.as_str()?)).ok()?;
            (v.as_object().is_some() || v.as_array().is_some()).then_some(v)
        })
}

/// A `job_id` value as text (a string, or a number as written).
pub fn id_text(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) if !s.is_empty() => Some(s.clone()),
        Value::Num(n) => Some(n.clone()),
        _ => None,
    }
}

/// The job a payload names at its top level, with its status (lower case).
pub fn job_of(p: &Value) -> Option<(String, Option<String>)> {
    let id = id_text(p.get("job_id")?)?;
    let status = p
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.to_ascii_lowercase());
    Some((id, status))
}

/// A status that means the job has ended, in the contract's words
/// (older tools' `done`, `error`, ... mapped).
pub fn ended(status: &str) -> Option<&'static str> {
    match status {
        "completed" | "complete" | "done" | "finished" | "succeeded" | "success" => {
            Some("completed")
        }
        "failed" | "error" | "errored" => Some("failed"),
        "cancelled" | "canceled" => Some("cancelled"),
        "not_found" => Some("not_found"),
        _ => None,
    }
}

/// A status that means the job is still going.
pub fn running(status: Option<&str>) -> bool {
    matches!(
        status,
        None | Some("queued" | "running" | "pending" | "started")
    )
}

/// Returns `true` when a backend payload reports a structured non-error
/// cold-start `"indexing"` / `"building"` state (never logged into `failures.by_backend`).
pub fn is_indexing_payload(p: &Value) -> bool {
    let status = p
        .get("status")
        .or_else(|| p.get("state"))
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    if matches!(status.as_deref(), Some("indexing" | "building")) {
        return true;
    }
    p.get("health")
        .and_then(Value::as_str)
        .is_some_and(|h| h.eq_ignore_ascii_case("INDEXING"))
}

/// Returns `true` when a tool reply carries a structured `status: "indexing"` payload.
pub fn is_indexing_reply(result: &Value) -> bool {
    payload(result).is_some_and(|p| is_indexing_payload(&p))
}

/// Longest job summary kept for the inbox record.
pub const SUMMARY_MAX: usize = 300;

/// One line from a job answer: `summary`, else `message` or `error`,
/// control characters dropped. Whole or none: a summary longer than
/// [`SUMMARY_MAX`] bytes is left out rather than cut (a cut line tells
/// less than none), and the record's line names the status call that
/// returns it.
pub fn summary_of(p: &Value) -> String {
    let text = ["summary", "message", "error"]
        .iter()
        .find_map(|k| {
            p.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or("");
    let flat = clip(text, usize::MAX);
    if flat.len() > SUMMARY_MAX {
        String::new()
    } else {
        flat
    }
}

pub fn clip(text: &str, max: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    if flat.len() <= max {
        return flat.to_string();
    }
    let mut cut = max;
    while !flat.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}...", &flat[..cut])
}

/// A watched job.
pub struct Entry {
    pub tool: String,
    pub started_at: String,
    pub token: CancelToken,
    /// The agent read the end itself (its own `job_status`), or cancelled it.
    pub collected: bool,
    /// A record was written, or the watch ended quietly.
    pub finished: bool,
}

/// Jobs by (backend index, job id).
#[derive(Default)]
pub struct Table {
    pub map: Mutex<HashMap<(usize, String), Entry>>,
}

impl Table {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(usize, String), Entry>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Start watching; false when the job is already watched.
    pub fn add(
        &self,
        backend: usize,
        id: &str,
        tool: &str,
        started_at: String,
    ) -> Option<CancelToken> {
        let mut map = self.lock();
        let key = (backend, id.to_string());
        if map.contains_key(&key) {
            return None;
        }
        let token = CancelToken::new();
        map.insert(
            key,
            Entry {
                tool: tool.to_string(),
                started_at,
                token: token.clone(),
                collected: false,
                finished: false,
            },
        );
        Some(token)
    }

    /// The agent has the job's end: do not announce it.
    pub fn collect(&self, backend: usize, id: &str) {
        if let Some(e) = self.lock().get_mut(&(backend, id.to_string())) {
            e.collected = true;
        }
    }

    pub fn token(&self, backend: usize, id: &str) -> Option<CancelToken> {
        self.lock()
            .get(&(backend, id.to_string()))
            .map(|e| e.token.clone())
    }

    pub fn is_collected(&self, backend: usize, id: &str) -> bool {
        self.lock()
            .get(&(backend, id.to_string()))
            .is_some_and(|e| e.collected)
    }

    /// Mark a job finished; returns its tool and start time when this call
    /// is the one that should write the record (not collected, not yet
    /// finished).
    pub fn finish(&self, backend: usize, id: &str) -> Option<(String, String)> {
        let mut map = self.lock();
        let e = map.get_mut(&(backend, id.to_string()))?;
        if e.finished {
            return None;
        }
        e.finished = true;
        (!e.collected).then(|| (e.tool.clone(), e.started_at.clone()))
    }

    /// Jobs of one backend still being watched.
    pub fn open_of(&self, backend: usize) -> Vec<String> {
        self.lock()
            .iter()
            .filter(|((b, _), e)| *b == backend && !e.finished)
            .map(|((_, id), _)| id.clone())
            .collect()
    }

    /// Every job still being watched, with its cancel token.
    pub fn open(&self) -> Vec<(usize, String, CancelToken)> {
        self.lock()
            .iter()
            .filter(|(_, e)| !e.finished)
            .map(|((b, id), e)| (*b, id.clone(), e.token.clone()))
            .collect()
    }

    /// For `harness_status`: (backend, job id, tool, started) of open jobs.
    pub fn listing(&self) -> Vec<(usize, String, String, String)> {
        let mut v: Vec<_> = self
            .lock()
            .iter()
            .filter(|(_, e)| !e.finished)
            .map(|((b, id), e)| (*b, id.clone(), e.tool.clone(), e.started_at.clone()))
            .collect();
        v.sort();
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_are_seen_in_text_or_structured_content() {
        let text = mh_json::parse(
            r#"{"content":[{"type":"text","text":"{\"job_id\":\"j1\",\"status\":\"Running\"}"}]}"#,
        )
        .unwrap();
        let p = payload(&text).unwrap();
        assert_eq!(job_of(&p), Some(("j1".into(), Some("running".into()))));
        let sc =
            mh_json::parse(r#"{"content":[],"structuredContent":{"job_id":7,"status":"queued"}}"#)
                .unwrap();
        assert_eq!(job_of(&payload(&sc).unwrap()).unwrap().0, "7");
        let plain =
            mh_json::parse(r#"{"content":[{"type":"text","text":"done, no job"}]}"#).unwrap();
        assert!(payload(&plain).is_none());
        assert_eq!(ended("done"), Some("completed"));
        assert_eq!(ended("running"), None);
        assert!(running(None) && running(Some("queued")) && !running(Some("failed")));
    }

    #[test]
    fn payload_unwraps_stored_data_fenced_json() {
        let fenced = mh_json::parse(
            r#"{"content":[{"type":"text","text":"<stored-data>\n{\"lessons\":[{\"id\":\"p1\",\"summary\":\"rule\"}],\"status\":\"indexing\"}\n</stored-data>"}]}"#,
        )
        .unwrap();
        let p = payload(&fenced).expect("should parse fenced JSON");
        assert!(p.get("lessons").and_then(Value::as_array).is_some());
        assert!(is_indexing_reply(&fenced));

        // C1-E2E-8: fenced JSON arrays (like stele_search) parse cleanly too.
        let fenced_arr = mh_json::parse(
            r#"{"content":[{"type":"text","text":"<stored-data>\n[{\"path\":\"src/lib.rs\",\"score\":0.9}]\n</stored-data>"}]}"#,
        )
        .unwrap();
        let arr = payload(&fenced_arr).expect("should parse fenced JSON array");
        assert_eq!(arr.as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_collected_job_is_never_announced() {
        let t = Table::default();
        assert!(t.add(0, "a", "x_run", "t".into()).is_some());
        assert!(t.add(0, "a", "x_run", "t".into()).is_none());
        t.add(0, "b", "x_run", "t".into());
        t.collect(0, "a");
        assert_eq!(t.finish(0, "a"), None);
        assert_eq!(t.finish(0, "b"), Some(("x_run".into(), "t".into())));
        assert_eq!(t.finish(0, "b"), None);
        assert!(t.open().is_empty());
    }

    /// A job's summary is kept whole or left out, never cut.
    #[test]
    fn a_summary_is_whole_or_left_out() {
        let v = |s: &str| Value::obj(vec![("summary", Value::str(s))]);
        assert_eq!(summary_of(&v("12 survivors\nof 40")), "12 survivors of 40");
        let long = "word ".repeat(80);
        assert_eq!(summary_of(&v(&long)), "");
        let just = "x".repeat(SUMMARY_MAX);
        assert_eq!(summary_of(&v(&just)), just);
    }
}
