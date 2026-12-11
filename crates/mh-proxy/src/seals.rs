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

/// The trimmed, non-empty string field `k` of `v`.
fn field<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Every object in `v` (at any depth, in document order) with both a
/// string `ref` and a string `stamp`; a ref seen twice is kept once (the
/// hub refuses a ref twice in one call), first wins.
fn objects(v: &Value) -> Vec<&Value> {
    let mut out: Vec<&Value> = Vec::new();
    walk(v, &mut out);
    out
}

fn walk<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(pairs) => {
            if let (Some(r), Some(_)) = (field(v, "ref"), field(v, "stamp")) {
                if !out.iter().any(|seen| field(seen, "ref") == Some(r)) {
                    out.push(v);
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

/// Every `{ref, stamp}` in `v` as the hub's seal item, in the state the
/// object itself states (see [`seal_of`]).
#[cfg(test)]
pub fn items(v: &Value) -> Vec<Value> {
    objects(v)
        .into_iter()
        .filter_map(|o| seal_of(o, None))
        .collect()
}

/// `<tool>:<agent>/<id>` split into its agent and id (a Libellus ref).
fn agent_and_id(r: &str) -> Option<(&str, &str)> {
    let (_, rest) = r.split_once(':')?;
    rest.split_once('/')
        .filter(|(a, i)| !a.is_empty() && !i.is_empty())
}

/// The id a retired Libellus note was retired by: its body's
/// `SUPERSEDED: by <id>` (what Libellus 1.9 writes).
fn retired_by(note: &Value) -> Option<String> {
    let body = field(note, "body")?;
    let at = body.find("SUPERSEDED: by ")? + "SUPERSEDED: by ".len();
    let id: String = body[at..]
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != ',' && *c != ';' && *c != ')')
        .collect();
    let id = id.trim_end_matches('.');
    (!id.is_empty()).then(|| id.to_string())
}

/// The hub's seal item for one note object with a `ref` and `stamp`:
/// - `superseded: true` with the note that replaced it known (its body's
///   `SUPERSEDED: by <id>`, else `by`): state `superseded`, `replaced_by`;
/// - any other closed note (`status` other than `open`, or superseded with
///   no successor known): state `done`, delivering the note at its stamp;
/// - `status: open`, or no status at all (Relatum's `written[]`): open, as
///   `{ref, stamp}`.
///
/// Before 0.12.0 every item went as `{ref, stamp}`, so the hub took a
/// resolved question, a finding or a retired state as open work.
pub fn seal_of(note: &Value, by: Option<&str>) -> Option<Value> {
    let r = field(note, "ref")?;
    let stamp = field(note, "stamp")?;
    let base = vec![("ref", Value::str(r)), ("stamp", Value::str(stamp))];
    let superseded = note.get("superseded").and_then(Value::as_bool) == Some(true);
    let status = field(note, "status");
    let successor = superseded
        .then(|| {
            retired_by(note)
                .and_then(|id| {
                    let (agent, _) = agent_and_id(r)?;
                    let tool = r.split_once(':')?.0;
                    Some(format!("{tool}:{agent}/{id}"))
                })
                .or_else(|| by.map(str::to_string))
        })
        .flatten()
        .filter(|s| s != r);
    let mut pairs = base;
    if let Some(s) = successor {
        pairs.push(("state", Value::str("superseded")));
        pairs.push(("replaced_by", Value::str(s)));
    } else if superseded || status.is_some_and(|s| s != "open") {
        pairs.push(("state", Value::str("done")));
        pairs.push((
            "delivers",
            Value::Array(vec![Value::str(format!("{r}@{stamp}"))]),
        ));
    }
    Some(Value::obj(pairs))
}

/// A Libellus note the reply names without its state: read it with the
/// backend's `get` before sealing it.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetch {
    pub agent: String,
    pub id: String,
    /// The note that retired it, when the reply says (a `retired` list).
    pub by: Option<String>,
}

/// What one fed reply seals: the items sealed as they stand and the notes
/// to read first.
#[derive(Debug, Default, PartialEq)]
pub struct Feed {
    pub items: Vec<Value>,
    pub fetch: Vec<Fetch>,
}

impl Feed {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.fetch.is_empty()
    }
}

/// The seals one successful write's reply gives (`backend`, its bare tool
/// name, the reply's payload; `agent` is the calling agent):
/// - every object with `ref` and `stamp`, in the state it states
///   ([`seal_of`]); a Libellus note with no `status` (a batch's `notes[]`)
///   is read first;
/// - Libellus's `retired: [ids]` (1.9: a new state retires the old, or
///   `supersedes`): each read and sealed `superseded` by the note that
///   retired it;
/// - `libellus_resolve` by `lane` or `keep` (`ids`, no rows): each read and
///   sealed as it now stands (closed, or open with its new stamp);
/// - Relatum's `supersede` (`old`, `new`, `written[]`): the old note sealed
///   `superseded` by the new.
pub fn plan(backend: &str, bare: &str, reply: &Value, agent: &str) -> Feed {
    let mut feed = Feed::default();
    // A Python-made server's `structuredContent` wraps the reply in
    // `{"result": {...}}` (Relatum 1.7's MCP server does).
    let reply = match reply.get("result") {
        Some(r) if r.as_object().is_some() && reply.as_object().is_some_and(|o| o.len() == 1) => r,
        _ => reply,
    };
    let objs = objects(reply);
    let libellus = backend == "libellus";
    // The agent whose notes these are: the reply's own refs say, else the
    // call's.
    let owner = objs
        .iter()
        .filter_map(|o| field(o, "ref").and_then(agent_and_id))
        .map(|(a, _)| a.to_string())
        .next()
        .unwrap_or_else(|| agent.to_string());
    let relatum_by = (backend == "relatum" && bare == "supersede")
        .then(|| (field(reply, "old"), field(reply, "new")))
        .and_then(|(o, n)| Some((o?, n?)));
    for o in &objs {
        let r = field(o, "ref").unwrap_or("");
        if libellus && field(o, "status").is_none() && o.get("superseded").is_none() {
            if let Some((a, id)) = agent_and_id(r) {
                feed.fetch.push(Fetch {
                    agent: a.to_string(),
                    id: id.to_string(),
                    by: None,
                });
                continue;
            }
        }
        if let Some((old, new)) = relatum_by {
            if let Some(head) = r.strip_suffix(old).filter(|h| h.ends_with(':')) {
                let by = format!("{head}{new}");
                let mut pairs = vec![
                    ("ref", Value::str(r)),
                    ("stamp", Value::str(field(o, "stamp").unwrap_or(""))),
                ];
                pairs.push(("state", Value::str("superseded")));
                pairs.push(("replaced_by", Value::str(by)));
                feed.items.push(Value::obj(pairs));
                continue;
            }
        }
        feed.items.extend(seal_of(o, None));
    }
    if libellus {
        // The note that did the retiring: the single reply's own ref.
        let by = field(reply, "ref").map(str::to_string);
        let named = |k: &str| -> Vec<String> {
            reply
                .get(k)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut add = |id: String, by: Option<String>| {
            let seen = feed.fetch.iter().any(|f| f.agent == owner && f.id == id)
                || feed.items.iter().any(|i| {
                    field(i, "ref")
                        .and_then(agent_and_id)
                        .is_some_and(|(a, x)| a == owner && x == id)
                });
            if !seen {
                feed.fetch.push(Fetch {
                    agent: owner.clone(),
                    id,
                    by,
                });
            }
        };
        for id in named("retired") {
            add(id, by.clone());
        }
        // resolve by lane or keep: ids, no rows.
        if bare == "resolve" {
            for id in named("ids") {
                add(id, None);
            }
        }
    }
    feed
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
                Value::str("each Libellus and Relatum write's ref and stamp, sealed in the hub (seal_put) for the calling agent: open, done or superseded as the note now stands"),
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

    fn json(items: &[Value]) -> Vec<String> {
        items.iter().map(Value::to_json).collect()
    }

    /// Field report 2026-12-11 (F2): a resolved question, a finding, a
    /// retired state and a superseded rule were sealed open, so the brief's
    /// "Open work" listed finished things. Shapes from Libellus 1.9.0 and
    /// Relatum 1.7.1 as they answer.
    #[test]
    fn closed_and_retired_notes_are_sealed_closed() {
        // Single writes carry their status: a question stays open, a
        // finding or a state is done, delivering the note at its stamp.
        let q = p(
            r#"{"ref":"libellus:main/q/one","id":"q/one","kind":"question","status":"open","stamp":"sha256-c1:a1"}"#,
        );
        let f = plan("libellus", "note", &q, "main");
        assert_eq!(
            json(&f.items),
            [r#"{"ref":"libellus:main/q/one","stamp":"sha256-c1:a1"}"#]
        );
        assert!(f.fetch.is_empty());
        // A new state retires the old one: the new note is done, the old is
        // read and sealed superseded by it.
        let state = p(
            r#"{"ref":"libellus:main/state-two","id":"state-two","kind":"context","status":"resolved","stamp":"sha256-c1:b2","retired":["state-one"]}"#,
        );
        let f = plan("libellus", "note", &state, "main");
        assert_eq!(
            json(&f.items),
            [
                r#"{"ref":"libellus:main/state-two","stamp":"sha256-c1:b2","state":"done","delivers":["libellus:main/state-two@sha256-c1:b2"]}"#
            ]
        );
        assert_eq!(
            f.fetch,
            [Fetch {
                agent: "main".into(),
                id: "state-one".into(),
                by: Some("libellus:main/state-two".into())
            }]
        );
        // What the read gives (libellus get), sealed: superseded, by the
        // note its body names.
        let old = p(
            r#"{"id":"state-one","ref":"libellus:main/state-one","kind":"context","status":"resolved","body":"Outcome: SUPERSEDED: by state-two","superseded":true,"stamp":"sha256-c1:c3"}"#,
        );
        assert_eq!(
            seal_of(&old, None).unwrap().to_json(),
            r#"{"ref":"libellus:main/state-one","stamp":"sha256-c1:c3","state":"superseded","replaced_by":"libellus:main/state-two"}"#
        );
        // Resolved with supersede and no successor named: done.
        let gone = p(
            r#"{"ref":"libellus:main/q/six","status":"resolved","body":"Outcome: replaced","superseded":true,"stamp":"sha256-c1:d4"}"#,
        );
        assert!(seal_of(&gone, None)
            .unwrap()
            .to_json()
            .contains(r#""state":"done""#));
        // Resolve by id and by items: rows with status resolved are done.
        let rows = p(
            r#"{"resolved":1,"notes":[{"id":"q/five","ref":"libellus:main/q/five","status":"resolved","stamp":"sha256-c1:e5"}]}"#,
        );
        let f = plan("libellus", "resolve", &rows, "main");
        assert!(f.items[0].to_json().contains(r#""state":"done""#));
        // By lane and keep: ids only, each read.
        let lane = p(r#"{"lane":"cut","resolved":2,"ids":["q/one","q/two"],"outcome":"done"}"#);
        let f = plan("libellus", "resolve", &lane, "builder-1");
        assert!(f.items.is_empty());
        let ids: Vec<(&str, &str)> = f
            .fetch
            .iter()
            .map(|x| (x.agent.as_str(), x.id.as_str()))
            .collect();
        assert_eq!(ids, [("builder-1", "q/one"), ("builder-1", "q/two")]);
        let keep = p(r#"{"kept":1,"ids":["q/six"],"renewed":"2026-12-11T06:06:03Z"}"#);
        assert_eq!(plan("libellus", "resolve", &keep, "main").fetch.len(), 1);
        // A batch's items carry no status: read, as is the state it retired.
        let batch = p(
            r#"{"written":2,"ids":["batch-state","bf"],"notes":[{"id":"batch-state","ref":"libellus:main/batch-state","stamp":"sha256-c1:f6"},{"id":"bf","ref":"libellus:main/bf","stamp":"sha256-c1:f7"}],"retired":["state-two"]}"#,
        );
        let f = plan("libellus", "note", &batch, "main");
        assert!(f.items.is_empty());
        let ids: Vec<&str> = f.fetch.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, ["batch-state", "bf", "state-two"]);
        // Relatum supersede: the old note superseded by the new.
        let sup = p(
            r#"{"old":"r-one","new":"r-two","written":[{"ref":"relatum:r-one","stamp":"sha256-c1:99"}]}"#,
        );
        assert_eq!(
            json(&plan("relatum", "supersede", &sup, "main").items),
            [
                r#"{"ref":"relatum:r-one","stamp":"sha256-c1:99","state":"superseded","replaced_by":"relatum:r-two"}"#
            ]
        );
        // As Relatum 1.7's server gives it (structuredContent wraps it).
        let wrapped = p(&format!(r#"{{"result":{}}}"#, sup.to_json()));
        assert_eq!(
            plan("relatum", "supersede", &wrapped, "main").items,
            plan("relatum", "supersede", &sup, "main").items
        );
        // Other Relatum writes: open, as before.
        let new = p(r#"{"id":"r-two","written":[{"ref":"relatum:r-two","stamp":"sha256-c1:98"}]}"#);
        assert_eq!(
            json(&plan("relatum", "new", &new, "main").items),
            [r#"{"ref":"relatum:r-two","stamp":"sha256-c1:98"}"#]
        );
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
