//! Faults that stand: the last failed calls of each backend, the seal
//! feed's trouble and the short list's entries that match nothing, kept in
//! the harness's folder for the project (`_harness/faults.json`).
//!
//! The MCP server writes the file as things go wrong (a failed call, a
//! seal the hub did not take, a rebuilt catalog); a restarted server reads
//! it back, so the record survives a restart of the server. `harness_status`
//! shows it whole, and the main agent's brief carries one line per standing
//! fault ([`brief_lines`]) without anyone asking. A record older than
//! [`MAX_AGE_S`] is from another session and is not read.
//!
//! What a failed call keeps: the tool, the agent its arguments name (MCP
//! does not say who called), the arguments' shape without their values,
//! the error's first line and the time. Never the values.

use crate::inbox;
use mh_json::Value;
use std::path::{Path, PathBuf};

/// The file in the harness folder.
pub const FILE: &str = "faults.json";

/// Failed calls kept per backend.
pub const RING: usize = 5;

/// A record older than this (seconds since it was written) is not read.
pub const MAX_AGE_S: u64 = 12 * 3600;

/// The longest error line kept.
const MAX_ERROR: usize = 200;

/// The longest arguments' shape kept.
const MAX_SHAPE: usize = 160;

/// A backend whose calls fail this often is a standing fault: at least
/// this many errors ...
const HIGH_ERRORS: u64 = 3;
/// ... and at least one call in this many failed.
const HIGH_ONE_IN: u64 = 4;

/// One failed call.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    /// The tool as the agent named it.
    pub tool: String,
    /// The agent the arguments named (`agent`, `agent_id` or `author`);
    /// empty when they named none.
    pub agent: String,
    /// The arguments' shape: keys and value types, no values ([`shape`]).
    pub args: String,
    /// The error's first line.
    pub error: String,
    /// When (UTC, `YYYY-MM-DDTHH:MM:SSZ`).
    pub at: String,
}

impl Failure {
    pub fn new(tool: &str, agent: &str, args: &Value, error: &str) -> Failure {
        Failure::shaped(tool, agent, &shape(args), error)
    }

    /// As [`Failure::new`], with the arguments' shape already taken.
    pub fn shaped(tool: &str, agent: &str, shape: &str, error: &str) -> Failure {
        Failure {
            tool: tool.to_string(),
            agent: agent.to_string(),
            args: shape.to_string(),
            error: first_line(error, MAX_ERROR),
            at: inbox::utc_now(),
        }
    }

    fn to_value(&self) -> Value {
        Value::obj(vec![
            ("tool", Value::str(self.tool.clone())),
            ("agent", Value::str(self.agent.clone())),
            ("args", Value::str(self.args.clone())),
            ("error", Value::str(self.error.clone())),
            ("at", Value::str(self.at.clone())),
        ])
    }

    fn from_value(v: &Value) -> Option<Failure> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let tool = s("tool");
        (!tool.is_empty()).then(|| Failure {
            tool,
            agent: s("agent"),
            args: s("args"),
            error: s("error"),
            at: s("at"),
        })
    }
}

/// One backend's calls, errors and last failed calls (newest last).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackendFaults {
    pub name: String,
    pub calls: u64,
    pub errors: u64,
    pub last: Vec<Failure>,
}

/// The seal feed's trouble (see the proxy's `seals.rs`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SealFeed {
    pub fed: u64,
    pub sealed: u64,
    pub failed: u64,
    pub last_error: String,
    pub at: String,
}

/// Everything kept.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Faults {
    pub backends: Vec<BackendFaults>,
    pub seal_feed: SealFeed,
    /// The short list's entries that match no tool that is on, one line each.
    pub unmatched: Vec<String>,
    /// The gate's state line, when a gate is red (written by whoever
    /// computes the gate; read only here).
    pub gate: Option<String>,
}

impl Faults {
    /// The entry for `backend`, made when absent.
    pub fn backend_mut(&mut self, backend: &str) -> &mut BackendFaults {
        if let Some(i) = self.backends.iter().position(|b| b.name == backend) {
            return &mut self.backends[i];
        }
        self.backends.push(BackendFaults {
            name: backend.to_string(),
            ..BackendFaults::default()
        });
        self.backends.last_mut().expect("just pushed")
    }

    /// Count one call of `backend`; a failed one is kept (the oldest of
    /// more than [`RING`] goes).
    pub fn count(&mut self, backend: &str, failure: Option<Failure>) {
        let b = self.backend_mut(backend);
        b.calls += 1;
        if let Some(f) = failure {
            b.errors += 1;
            b.last.push(f);
            if b.last.len() > RING {
                let extra = b.last.len() - RING;
                b.last.drain(..extra);
            }
        }
    }

    pub fn to_value(&self) -> Value {
        let backends = self
            .backends
            .iter()
            .filter(|b| b.calls > 0 || !b.last.is_empty())
            .map(|b| {
                Value::obj(vec![
                    ("name", Value::str(b.name.clone())),
                    ("calls", Value::int(b.calls as i64)),
                    ("errors", Value::int(b.errors as i64)),
                    (
                        "last_failed",
                        Value::Array(b.last.iter().map(Failure::to_value).collect()),
                    ),
                ])
            })
            .collect();
        let sf = &self.seal_feed;
        let mut v = Value::obj(vec![
            ("updated_at", Value::str(inbox::utc_now())),
            ("backends", Value::Array(backends)),
            (
                "seal_feed",
                Value::obj(vec![
                    ("fed", Value::int(sf.fed as i64)),
                    ("sealed", Value::int(sf.sealed as i64)),
                    ("failed", Value::int(sf.failed as i64)),
                    ("last_error", Value::str(sf.last_error.clone())),
                    ("at", Value::str(sf.at.clone())),
                ]),
            ),
            (
                "unmatched",
                Value::Array(self.unmatched.iter().cloned().map(Value::str).collect()),
            ),
        ]);
        if let Some(g) = &self.gate {
            v.set("gate", Value::str(g.clone()));
        }
        v
    }

    pub fn from_value(v: &Value) -> Faults {
        let n = |o: &Value, k: &str| o.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
        let s = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let backends = v
            .get("backends")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|b| {
                        let name = s(b, "name");
                        (!name.is_empty()).then(|| BackendFaults {
                            calls: n(b, "calls"),
                            errors: n(b, "errors"),
                            last: b
                                .get("last_failed")
                                .and_then(Value::as_array)
                                .map(|l| l.iter().filter_map(Failure::from_value).collect())
                                .unwrap_or_default(),
                            name,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let seal_feed = v
            .get("seal_feed")
            .map(|f| SealFeed {
                fed: n(f, "fed"),
                sealed: n(f, "sealed"),
                failed: n(f, "failed"),
                last_error: s(f, "last_error"),
                at: s(f, "at"),
            })
            .unwrap_or_default();
        let unmatched = v
            .get("unmatched")
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let gate = v
            .get("gate")
            .and_then(Value::as_str)
            .filter(|g| !g.trim().is_empty())
            .map(str::to_string);
        Faults {
            backends,
            seal_feed,
            unmatched,
            gate,
        }
    }
}

/// The file's path in a harness folder.
pub fn path(harness: &Path) -> PathBuf {
    harness.join(FILE)
}

/// The record in `harness`, when there is one written in the last
/// [`MAX_AGE_S`] seconds.
pub fn load(harness: &Path) -> Option<Faults> {
    let text = std::fs::read_to_string(path(harness)).ok()?;
    let v = mh_json::parse(text.trim()).ok()?;
    let at = v
        .get("updated_at")
        .and_then(Value::as_str)
        .and_then(inbox::parse_utc)?;
    let now = inbox::parse_utc(&inbox::utc_now())?;
    (now.saturating_sub(at) <= MAX_AGE_S).then(|| Faults::from_value(&v))
}

/// Write the record (to a new file, then renamed over the old one, so a
/// reader never sees half of it).
pub fn save(harness: &Path, f: &Faults) -> Result<(), String> {
    std::fs::create_dir_all(harness)
        .map_err(|e| format!("cannot create {}: {e}", harness.display()))?;
    let dest = path(harness);
    let tmp = harness.join(format!("{FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, f.to_value().to_json() + "\n")
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    // Windows: a reader or a virus scanner may hold the old file a moment.
    let mut last = None;
    for _ in 0..20 {
        match std::fs::rename(&tmp, &dest) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!(
        "cannot write {}: {}",
        dest.display(),
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// One line per standing fault, for the brief's Setup section: the seal
/// feed failing, a short-list entry that matches nothing, a backend whose
/// calls fail often (with its last failure), a red gate.
pub fn brief_lines(f: &Faults) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(g) = &f.gate {
        out.push(format!("- Gate: {g}"));
    }
    let sf = &f.seal_feed;
    if sf.failed > 0 {
        out.push(format!(
            "- Seal feed: {} writes not sealed in the hub ({} sealed); last: {}",
            sf.failed,
            sf.sealed,
            first_line(&sf.last_error, MAX_ERROR)
        ));
    }
    for u in f.unmatched.iter().take(3) {
        out.push(format!("- Short list: {u}"));
    }
    if f.unmatched.len() > 3 {
        out.push(format!(
            "- Short list: {} more entries match nothing (harness_status, tools.unmatched)",
            f.unmatched.len() - 3
        ));
    }
    for b in &f.backends {
        if b.errors >= HIGH_ERRORS && b.errors * HIGH_ONE_IN >= b.calls {
            let last = b
                .last
                .last()
                .map(|l| format!("; last: {} {} -> {}", l.tool, l.args, l.error))
                .unwrap_or_default();
            out.push(format!(
                "- {}: {} of {} calls failed{last} (harness_status, failures, keeps the last {RING})",
                b.name, b.errors, b.calls
            ));
        }
    }
    out
}

/// The shape of a call's arguments without their values: keys with the
/// type of each value (`{"ids":string(json array)}`), at most
/// [`MAX_SHAPE`] characters.
pub fn shape(v: &Value) -> String {
    let mut s = shape_of(v, 0);
    if s.chars().count() > MAX_SHAPE {
        s = s.chars().take(MAX_SHAPE - 3).collect::<String>() + "...";
    }
    s
}

fn shape_of(v: &Value, depth: usize) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(_) => "bool".into(),
        Value::Num(_) => "number".into(),
        Value::Str(s) => {
            let t = s.trim_start();
            if (t.starts_with('[') || t.starts_with('{')) && mh_json::parse(s.trim()).is_ok() {
                let what = if t.starts_with('[') {
                    "array"
                } else {
                    "object"
                };
                format!("string(json {what})")
            } else {
                "string".into()
            }
        }
        Value::Array(items) => match items.first() {
            Some(first) if depth < 2 => {
                format!("[{}; {}]", shape_of(first, depth + 1), items.len())
            }
            _ => format!("[{}]", items.len()),
        },
        Value::Object(pairs) if depth < 2 => {
            let inner: Vec<String> = pairs
                .iter()
                .map(|(k, x)| {
                    format!(
                        "{}:{}",
                        Value::str(k.clone()).to_json(),
                        shape_of(x, depth + 1)
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        Value::Object(_) => "object".into(),
    }
}

/// The first non-empty line of `s`, trimmed, at most `max` characters.
fn first_line(s: &str, max: usize) -> String {
    let line = s
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.chars().count() > max {
        line.chars().take(max - 3).collect::<String>() + "..."
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Value {
        mh_json::parse(s).unwrap()
    }

    /// A field report: Relatum failed 108 of 175 calls and the harness kept
    /// the count but not the calls. The shape says what was wrong without
    /// the values.
    #[test]
    fn the_shape_keeps_keys_and_types_and_no_values() {
        assert_eq!(shape(&p(r#"{"id":"m6/secret-name"}"#)), r#"{"id":string}"#);
        assert_eq!(
            shape(&p(r#"{"ids":"[\"a\", \"b\"]"}"#)),
            r#"{"ids":string(json array)}"#
        );
        assert_eq!(
            shape(&p(r#"{"ids":["a","b"],"last":2,"x":{"y":true},"n":null}"#)),
            r#"{"ids":[string; 2],"last":number,"x":{"y":bool},"n":null}"#
        );
        assert!(!shape(&p(r#"{"id":"m6/secret-name"}"#)).contains("secret"));
        let long = format!(
            r#"{{{}}}"#,
            (0..60)
                .map(|i| format!(r#""k{i}":1"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(shape(&p(&long)).chars().count() <= MAX_SHAPE);
    }

    #[test]
    fn the_ring_keeps_the_last_few_and_the_counts() {
        let mut f = Faults::default();
        for i in 0..8 {
            let fail = (i % 2 == 0)
                .then(|| Failure::new(&format!("relatum_get{i}"), "b1", &p("{}"), "bad\nmore"));
            f.count("relatum", fail);
        }
        let b = &f.backends[0];
        assert_eq!((b.calls, b.errors, b.last.len()), (8, 4, 4));
        for i in 0..10 {
            f.count(
                "relatum",
                Some(Failure::new(&format!("t{i}"), "", &p("{}"), "e")),
            );
        }
        let b = &f.backends[0];
        assert_eq!(b.last.len(), RING);
        assert_eq!(b.last.last().unwrap().tool, "t9");
        assert_eq!(b.last[0].tool, "t5");
    }

    /// Survives a restart: written, read back the same; an old record is
    /// not read.
    #[test]
    fn saved_and_loaded_and_an_old_record_is_not_read() {
        let dir = std::env::temp_dir().join(format!("mh-faults-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut f = Faults::default();
        f.count(
            "relatum",
            Some(Failure::new(
                "relatum_get",
                "b1",
                &p(r#"{"id":"x"}"#),
                "missing ids",
            )),
        );
        f.count("relatum", None);
        f.seal_feed.failed = 2;
        f.seal_feed.last_error = "no seal_put".into();
        f.unmatched.push("hub_plan_get: matches no tool".into());
        save(&dir, &f).unwrap();
        let back = load(&dir).unwrap();
        let mut want = f.clone();
        // `at` is written with the record; compare the rest.
        want.backends[0].last[0].at = back.backends[0].last[0].at.clone();
        assert_eq!(back, want);
        let old = std::fs::read_to_string(path(&dir)).unwrap().replacen(
            &inbox::utc_now()[..4],
            "2001",
            1,
        );
        std::fs::write(path(&dir), old).unwrap();
        assert!(load(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The brief carries one line per standing fault, unasked.
    #[test]
    fn standing_faults_make_one_line_each() {
        let mut f = Faults::default();
        assert!(brief_lines(&f).is_empty());
        for _ in 0..3 {
            f.count(
                "relatum",
                Some(Failure::new(
                    "relatum_get",
                    "b1",
                    &p(r#"{"id":"x"}"#),
                    "missing required argument ids",
                )),
            );
        }
        f.count("relatum", None);
        // One error in many calls is not a standing fault.
        f.count(
            "stele",
            Some(Failure::new("stele_find_definition", "", &p("{}"), "e")),
        );
        for _ in 0..20 {
            f.count("stele", None);
        }
        f.seal_feed.failed = 43;
        f.seal_feed.last_error = "libellus_note: seals not recorded in the hub: x".into();
        f.unmatched
            .push("hub_plan_get: matches no tool that is on in hub".into());
        f.gate = Some("red for the diff of r6-x (base..head): 2 suppressions".into());
        let lines = brief_lines(&f);
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[0].starts_with("- Gate: red"), "{lines:?}");
        assert!(
            lines[1].starts_with("- Seal feed: 43 writes not sealed"),
            "{lines:?}"
        );
        assert!(lines[2].contains("hub_plan_get"), "{lines:?}");
        assert!(
            lines[3].starts_with(r#"- relatum: 3 of 4 calls failed; last: relatum_get {"id":string} -> missing required argument ids"#),
            "{lines:?}"
        );
    }
}
