//! Calls per backend and per tool, one file per MCP session.
//!
//! The proxy counts every `tools/call` it answers (native tools under
//! `harness`) and saves the counts in `<harness dir>/usage/` ([`dir`]):
//! periodically and when the session ends. The next session's brief reads
//! the last finished one ([`previous`]) and can say "last session: stele 0
//! calls, probatio 0". The proxy cannot tell which agent made a call (MCP
//! carries no caller), so the counts are per session, not per agent.

use mh_json::Value;
use std::path::{Path, PathBuf};

/// Session files kept per project; older ones are removed.
pub const KEEP: usize = 20;

pub fn dir(harness: &Path) -> PathBuf {
    harness.join("usage")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackendUse {
    pub name: String,
    pub calls: u64,
    /// Calls answered with an error (`isError` or a JSON-RPC error).
    pub errors: u64,
    /// Exposed tool name -> calls, in name order.
    pub tools: Vec<(String, u64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// `<start in ms since 1970>-<pid>`; also the file name.
    pub id: String,
    pub started_at: String,
    pub updated_at: String,
    /// The session ended normally (its client closed the connection).
    pub ended: bool,
    /// Every backend, with zero counts too, plus `harness` for native tools.
    pub backends: Vec<BackendUse>,
}

impl Session {
    pub fn to_value(&self) -> Value {
        let backends = self
            .backends
            .iter()
            .map(|b| {
                let mut tools = Value::obj(vec![]);
                for (t, n) in &b.tools {
                    tools.set(t, Value::int(*n as i64));
                }
                Value::obj(vec![
                    ("name", Value::str(b.name.clone())),
                    ("calls", Value::int(b.calls as i64)),
                    ("errors", Value::int(b.errors as i64)),
                    ("tools", tools),
                ])
            })
            .collect();
        Value::obj(vec![
            ("id", Value::str(self.id.clone())),
            ("started_at", Value::str(self.started_at.clone())),
            ("updated_at", Value::str(self.updated_at.clone())),
            ("ended", Value::Bool(self.ended)),
            (
                "note",
                Value::str("calls per session; the harness cannot tell which agent made a call"),
            ),
            ("backends", Value::Array(backends)),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Session> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let n = |x: &Value, k: &str| x.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
        let backends = v
            .get("backends")?
            .as_array()?
            .iter()
            .filter_map(|b| {
                Some(BackendUse {
                    name: b.get("name")?.as_str()?.to_string(),
                    calls: n(b, "calls"),
                    errors: n(b, "errors"),
                    tools: b
                        .get("tools")
                        .and_then(Value::as_object)
                        .map(|pairs| {
                            pairs
                                .iter()
                                .map(|(k, c)| (k.clone(), c.as_i64().unwrap_or(0).max(0) as u64))
                                .collect()
                        })
                        .unwrap_or_default(),
                })
            })
            .collect();
        Some(Session {
            id: s("id")?,
            started_at: s("started_at").unwrap_or_default(),
            updated_at: s("updated_at").unwrap_or_default(),
            ended: v.get("ended").and_then(Value::as_bool).unwrap_or(false),
            backends,
        })
    }

    /// `last session: stele 0 calls, probatio 0, ...`, backends with the
    /// fewest calls first (unused ones are the news), `harness` left out.
    pub fn line(&self) -> String {
        let mut list: Vec<&BackendUse> = self
            .backends
            .iter()
            .filter(|b| b.name != "harness")
            .collect();
        list.sort_by(|a, b| a.calls.cmp(&b.calls).then_with(|| a.name.cmp(&b.name)));
        let parts: Vec<String> = list
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if i == 0 {
                    format!(
                        "{} {} call{}",
                        b.name,
                        b.calls,
                        if b.calls == 1 { "" } else { "s" }
                    )
                } else {
                    format!("{} {}", b.name, b.calls)
                }
            })
            .collect();
        format!("last session: {}", parts.join(", "))
    }
}

/// Save a session into `dir` (one file per session id) and remove all but
/// the newest [`KEEP`] files.
pub fn save(dir: &Path, s: &Session) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.json", s.id));
    std::fs::write(&path, s.to_value().to_json() + "\n")
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let mut files = session_files(dir);
    if files.len() > KEEP {
        files.sort();
        for old in &files[..files.len() - KEEP] {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(())
}

fn session_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect()
        })
        .unwrap_or_default()
}

/// Every session in `dir`, newest first (by start time in the id).
pub fn load_all(dir: &Path) -> Vec<Session> {
    let mut out: Vec<Session> = session_files(dir)
        .iter()
        .filter_map(|p| {
            let text = std::fs::read_to_string(p).ok()?;
            Session::from_value(&mh_json::parse(text.trim()).ok()?)
        })
        .collect();
    let start = |s: &Session| {
        s.id.split('-')
            .next()
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(0)
    };
    out.sort_by(|a, b| start(b).cmp(&start(a)).then_with(|| b.id.cmp(&a.id)));
    out
}

/// The newest session that ended, for "last session: ..." in a brief. A
/// session still running (this one, or another window on the project) is
/// skipped.
pub fn previous(dir: &Path) -> Option<Session> {
    load_all(dir).into_iter().find(|s| s.ended)
}

/// Calls per exposed tool over `sessions`, most called first (then by
/// name). The native `harness_*` tools (backend `harness`) are left out:
/// they are always listed. For `mem-harness used-tools`.
pub fn tool_totals(sessions: &[Session]) -> Vec<(String, u64)> {
    let mut totals: std::collections::BTreeMap<&str, u64> = Default::default();
    for s in sessions {
        for b in s.backends.iter().filter(|b| b.name != "harness") {
            for (t, n) in b.tools.iter().filter(|(_, n)| *n > 0) {
                *totals.entry(t.as_str()).or_default() += n;
            }
        }
    }
    let mut out: Vec<(String, u64)> = totals
        .into_iter()
        .map(|(t, n)| (t.to_string(), n))
        .collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_add_up_across_sessions_without_the_harness_tools() {
        let s = |tools: &[(&str, &str, u64)]| Session {
            id: "1-1".into(),
            backends: ["vigil", "libellus", "harness"]
                .iter()
                .map(|b| BackendUse {
                    name: b.to_string(),
                    tools: tools
                        .iter()
                        .filter(|(o, _, _)| o == b)
                        .map(|(_, t, n)| (t.to_string(), *n))
                        .collect(),
                    ..BackendUse::default()
                })
                .collect(),
            ..Session::default()
        };
        let a = s(&[
            ("vigil", "vigil_stale", 2),
            ("harness", "harness_status", 9),
        ]);
        let b = s(&[
            ("vigil", "vigil_stale", 1),
            ("libellus", "libellus_note", 3),
            ("libellus", "libellus_get", 0),
            ("vigil", "vigil_list", 3),
        ]);
        assert_eq!(
            tool_totals(&[a, b]),
            [
                ("libellus_note".to_string(), 3),
                ("vigil_list".to_string(), 3),
                ("vigil_stale".to_string(), 3)
            ]
        );
        assert!(tool_totals(&[]).is_empty());
    }

    #[test]
    fn sessions_round_trip_and_previous_skips_running_ones() {
        let dir = std::env::temp_dir().join(format!("mh-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let session = |id: &str, ended: bool, stele: u64| Session {
            id: id.into(),
            started_at: "2026-11-29T06:00:00Z".into(),
            updated_at: "2026-11-29T07:00:00Z".into(),
            ended,
            backends: vec![
                BackendUse {
                    name: "stele".into(),
                    calls: stele,
                    errors: 0,
                    tools: vec![("stele_find_references".into(), stele)],
                },
                BackendUse {
                    name: "probatio".into(),
                    ..BackendUse::default()
                },
                BackendUse {
                    name: "harness".into(),
                    calls: 4,
                    ..BackendUse::default()
                },
            ],
        };
        save(&dir, &session("1000-7", true, 3)).unwrap();
        save(&dir, &session("2000-8", true, 1)).unwrap();
        save(&dir, &session("3000-9", false, 0)).unwrap();
        let prev = previous(&dir).unwrap();
        assert_eq!(prev, session("2000-8", true, 1));
        assert_eq!(prev.line(), "last session: probatio 0 calls, stele 1");
        for i in 0..KEEP as u64 + 5 {
            save(&dir, &session(&format!("{}-1", 4000 + i), true, 0)).unwrap();
        }
        assert_eq!(load_all(&dir).len(), KEEP);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
