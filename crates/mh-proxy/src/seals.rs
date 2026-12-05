//! The registry feed (Sigillum wiring, docs/WIRING.md in that repository):
//! after a Libellus or Relatum write succeeds through the proxy, every
//! object in its reply with both a string `ref` and a string `stamp` is
//! sealed in CoordinationHub (`seal_put`), owned by the calling agent.
//!
//! Shape-agnostic on purpose (Libellus: top level, `notes[]`, resolve rows;
//! Relatum: `written[]`), so neither tool's reply has to change for the
//! harness. The feed never changes or fails the reply it reads: it runs
//! after the reply is made, and its problems go to `harness_status`
//! (`seal_feed`) and one stderr line per distinct problem.

use mh_core::identity::valid_agent;
use mh_json::Value;

/// The backend that keeps seals.
pub const HUB: &str = "hub";

/// The hub's own name of the tool that records seals.
pub const SEAL_PUT: &str = "seal_put";

/// The writes whose replies are fed: (backend, its own tool name without
/// `strip_prefix`).
pub const FED: &[(&str, &str)] = &[
    ("libellus", "note"),
    ("libellus", "resolve"),
    ("libellus", "promote"),
    ("relatum", "new"),
    ("relatum", "edit"),
    ("relatum", "supersede"),
    ("relatum", "append"),
];

/// Is a successful call of this backend's tool fed to the hub?
pub fn fed(backend: &str, bare: &str) -> bool {
    FED.iter().any(|(b, t)| *b == backend && *t == bare)
}

/// Every object in `v` (at any depth, in document order) with both a
/// string `ref` and a string `stamp`, as `{ref, stamp}`; a ref seen twice
/// is kept once (the hub refuses a ref twice in one call), first wins.
pub fn items(v: &Value) -> Vec<Value> {
    let mut out: Vec<(String, String)> = Vec::new();
    walk(v, &mut out);
    out.into_iter()
        .map(|(r, s)| Value::obj(vec![("ref", Value::str(r)), ("stamp", Value::str(s))]))
        .collect()
}

fn walk(v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::Object(pairs) => {
            let field = |k: &str| {
                pairs
                    .iter()
                    .find(|(pk, _)| pk == k)
                    .and_then(|(_, pv)| pv.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            };
            if let (Some(r), Some(s)) = (field("ref"), field("stamp")) {
                if !out.iter().any(|(seen, _)| seen == r) {
                    out.push((r.to_string(), s.to_string()));
                }
            }
            for (_, child) in pairs {
                walk(child, out);
            }
        }
        Value::Array(list) => {
            for child in list {
                walk(child, out);
            }
        }
        _ => {}
    }
}

/// The agent a call was made for: its `agent`, `agent_id` or `author`
/// argument when that is a harness agent name, else `fallback` (the
/// session's identity: MCP does not say which agent called).
pub fn agent_of(args: &Value, fallback: &str) -> String {
    ["agent", "agent_id", "author"]
        .iter()
        .filter_map(|k| args.get(k).and_then(Value::as_str))
        .map(str::trim)
        .find(|a| valid_agent(a))
        .unwrap_or(fallback)
        .to_string()
}

/// What the feed did this session, for `harness_status`.
#[derive(Default)]
pub struct Stats {
    /// Calls whose seals the hub took.
    pub fed: u64,
    /// Seals the hub took.
    pub sealed: u64,
    /// Calls whose seals the hub refused or could not take.
    pub failed: u64,
    /// The latest problem, with the tool it came from.
    pub last_error: Option<String>,
}

impl Stats {
    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            ("fed", Value::int(self.fed as i64)),
            ("sealed", Value::int(self.sealed as i64)),
            ("failed", Value::int(self.failed as i64)),
            (
                "last_error",
                self.last_error
                    .clone()
                    .map(Value::str)
                    .unwrap_or(Value::Null),
            ),
            (
                "note",
                Value::str("each Libellus and Relatum write's ref and stamp, sealed in the hub (seal_put) for the calling agent"),
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Value {
        mh_json::parse(s).unwrap()
    }

    #[test]
    fn finds_refs_and_stamps_at_any_depth_once_each() {
        // Libellus note: top level; resolve: rows; Relatum: written[].
        let v = p(
            r#"{"ref":"libellus:main/q1","stamp":"sha256-c1:a","notes":[{"ref":"libellus:main/q2","stamp":"sha256-c1:b"},{"ref":"libellus:main/q1","stamp":"sha256-c1:z"}],"written":[{"ref":"relatum:net/x","stamp":"sha256-c1:c"}],"other":{"ref":"no-stamp"},"n":[1,{"stamp":"sha256-c1:d"}],"bad":{"ref":1,"stamp":"sha256-c1:e"}}"#,
        );
        let got: Vec<String> = items(&v).iter().map(Value::to_json).collect();
        assert_eq!(
            got,
            vec![
                r#"{"ref":"libellus:main/q1","stamp":"sha256-c1:a"}"#,
                r#"{"ref":"libellus:main/q2","stamp":"sha256-c1:b"}"#,
                r#"{"ref":"relatum:net/x","stamp":"sha256-c1:c"}"#,
            ]
        );
        assert!(items(&p(r#"{"ok":true}"#)).is_empty());
    }

    #[test]
    fn the_calling_agent_comes_from_the_arguments_when_it_is_a_name() {
        assert_eq!(
            agent_of(&p(r#"{"agent":"explore-c3d4"}"#), "main"),
            "explore-c3d4"
        );
        assert_eq!(
            agent_of(&p(r#"{"author":"builder-1"}"#), "main"),
            "builder-1"
        );
        assert_eq!(agent_of(&p(r#"{"author":"Jane Doe"}"#), "main"), "main");
        assert_eq!(agent_of(&p(r#"{}"#), "main"), "main");
    }

    #[test]
    fn only_the_writes_are_fed() {
        assert!(fed("libellus", "note") && fed("relatum", "append"));
        assert!(!fed("libellus", "get") && !fed("relatum", "ls") && !fed("hub", "note"));
    }
}
