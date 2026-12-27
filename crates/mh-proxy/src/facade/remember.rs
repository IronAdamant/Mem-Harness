//! `harness_remember` composite memory write facade.
//!
//! Routes writes cleanly by `(scope, kind)` to the single-owner backend:
//! - `relatum_new` for repo rules/decisions/constraints
//! - `libellus_note` for ephemeral task/question/finding/state/handoff notes
//! - `mnema_remember` for cross-repo semantic lessons
//! - `praxis_ingest` for behavioral failure lessons/anti-patterns

use super::{
    attach_route, common_schema_props, shape_facade, BackendInvoker, CallOutcome, REMEMBER_TOOL,
};
use mh_json::Value;

pub fn def() -> Value {
    let mut props = vec![
        (
            "scope",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Memory scope: repo | session | cross_repo | behavioral (default repo).",
                    ),
                ),
            ]),
        ),
        (
            "kind",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Item kind: decision | constraint | convention | task | question | finding | state | handoff | lesson | anti_pattern.",
                    ),
                ),
            ]),
        ),
        (
            "id",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Optional slug id for relatum_new (auto-derived deterministically from title when omitted).",
                    ),
                ),
            ]),
        ),
        (
            "title",
            Value::obj(vec![
                ("type", Value::str("string")),
                ("description", Value::str("Short 1-line summary/title of the item.")),
            ]),
        ),
        (
            "body",
            Value::obj(vec![
                ("type", Value::str("string")),
                ("description", Value::str("Full rationale, evidence, or body text.")),
            ]),
        ),
        (
            "agent",
            Value::obj(vec![
                ("type", Value::str("string")),
                ("description", Value::str("Optional agent name (default main).")),
            ]),
        ),
    ];
    props.extend(common_schema_props());
    Value::obj(vec![
        ("name", Value::str(REMEMBER_TOOL)),
        (
            "description",
            Value::str(
                "Route a memory write by (scope, kind) to its single owner: relatum_new (repo rules/decisions), \
                 libellus_note (session task/question/finding/state), mnema_remember (cross_repo semantic lesson), or \
                 praxis_ingest (behavioral lesson/anti_pattern). Params: scope?, kind, id?, title, body?, agent?, project_root?.",
            ),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                ("properties", Value::obj(props)),
                (
                    "required",
                    Value::Array(vec![Value::str("kind"), Value::str("title")]),
                ),
            ]),
        ),
        ("annotations", Value::obj(vec![("readOnlyHint", Value::Bool(false))])),
    ])
}

/// Choose the single owner `(backend, tool_name)` for `(scope, kind)`.
pub fn route_remember(scope: &str, kind: &str) -> (&'static str, &'static str) {
    let sc = scope.trim().to_ascii_lowercase();
    let kd = kind.trim().to_ascii_lowercase();
    match (sc.as_str(), kd.as_str()) {
        ("behavioral" | "praxis", _) | (_, "anti_pattern" | "failure_lesson" | "guardrail") => {
            ("praxis", "praxis_ingest")
        }
        ("cross_repo" | "cross-repo" | "global" | "mnema", _) | (_, "lesson" | "semantic") => {
            ("mnema", "mnema_remember")
        }
        ("session" | "ephemeral" | "libellus", _)
        | (_, "task" | "question" | "finding" | "state" | "handoff") => {
            ("libellus", "libellus_note")
        }
        _ => ("relatum", "relatum_new"),
    }
}

fn slug_segment(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "entry".to_string()
    } else {
        trimmed
    }
}

fn relatum_kind(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "constraint" => "constraint",
        "convention" => "convention",
        "context" => "context",
        "format" => "format",
        "finding" => "finding",
        "attempt" => "attempt",
        "log" => "log",
        _ => "decision",
    }
}

fn libellus_kind(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "decision" => "decision",
        "dead-end" | "dead_end" => "dead-end",
        "question" => "question",
        "finding" => "finding",
        // `state`, `handoff`, `task`, and `context` map cleanly into Libellus's strict enum.
        _ => "context",
    }
}

fn mnema_memory_type(kind: &str) -> &'static str {
    match kind.trim().to_ascii_lowercase().as_str() {
        "decision" => "decision",
        "preference" => "preference",
        "fact" => "fact",
        "reference" => "reference",
        "note" => "note",
        "procedure" | "convention" | "constraint" => "procedure",
        "context" => "context",
        "event" => "event",
        _ => "insight",
    }
}

pub fn run(
    args: &Value,
    route_root: Option<&str>,
    allow_home: bool,
    call: &BackendInvoker<'_>,
) -> Result<Value, String> {
    let scope = match args.get("scope") {
        None | Some(Value::Null) => "repo",
        Some(Value::Str(s)) => {
            let trimmed = s.trim();
            let low = trimmed.to_ascii_lowercase();
            if !matches!(
                low.as_str(),
                "repo"
                    | "relatum"
                    | "session"
                    | "ephemeral"
                    | "libellus"
                    | "cross_repo"
                    | "cross-repo"
                    | "global"
                    | "mnema"
                    | "behavioral"
                    | "praxis"
            ) {
                return Err(format!(
                    "harness_remember: invalid `scope` '{}' (expected repo | session | cross_repo | behavioral)",
                    mh_core::text::summary(trimmed, 256)
                ));
            }
            trimmed
        }
        Some(_) => return Err("harness_remember: `scope` must be a string.".to_string()),
    };
    let kind = args
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("harness_remember requires non-empty `kind`.")?;
    let kind_low = kind.to_ascii_lowercase();
    if !matches!(
        kind_low.as_str(),
        "decision"
            | "constraint"
            | "convention"
            | "context"
            | "format"
            | "attempt"
            | "log"
            | "task"
            | "question"
            | "finding"
            | "state"
            | "handoff"
            | "dead-end"
            | "dead_end"
            | "lesson"
            | "semantic"
            | "insight"
            | "preference"
            | "fact"
            | "reference"
            | "note"
            | "procedure"
            | "event"
            | "anti_pattern"
            | "failure_lesson"
            | "guardrail"
    ) {
        return Err(format!(
            "harness_remember: invalid `kind` '{}' (expected decision | constraint | convention | task | question | finding | state | handoff | lesson | anti_pattern)",
            mh_core::text::summary(kind, 256)
        ));
    }
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("harness_remember requires non-empty `title`.")?;
    let body = args.get("body").and_then(Value::as_str).unwrap_or(title);
    let agent = args.get("agent").and_then(Value::as_str).unwrap_or("main");
    let explicit_id = args
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let verbose = args
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let (owner, tool) = route_remember(scope, kind);
    let payload = match owner {
        "relatum" => {
            let rk = relatum_kind(kind);
            let id = explicit_id
                .map(str::to_string)
                .unwrap_or_else(|| format!("{rk}/{}", slug_segment(title)));
            Value::obj(vec![
                ("id", Value::str(id)),
                ("kind", Value::str(rk)),
                ("summary", Value::str(title)),
                ("body", Value::str(body)),
                ("author", Value::str(agent)),
            ])
        }
        "libellus" => {
            let lk = libellus_kind(kind);
            let mut obj = Value::obj(vec![
                ("agent", Value::str(agent)),
                ("kind", Value::str(lk)),
                ("summary", Value::str(title)),
                ("body", Value::str(body)),
            ]);
            let low = kind.to_ascii_lowercase();
            if low != lk {
                obj.set("tags", Value::Array(vec![Value::str(low)]));
            }
            obj
        }
        "mnema" => {
            let content = if body.trim().is_empty() || body.trim() == title {
                title.to_string()
            } else {
                format!("{title}\n\n{body}")
            };
            Value::obj(vec![
                ("content", Value::str(content)),
                ("memory_type", Value::str(mnema_memory_type(kind))),
                ("author", Value::str(agent)),
            ])
        }
        _ => {
            let err_key = slug_segment(title);
            let sig_hash = format!(
                "sha256:{}",
                mh_core::velum::crypto::sha256_hex(format!("{kind}:{title}:{body}").as_bytes())
            );
            Value::obj(vec![
                ("agent_id", Value::str(agent)),
                ("role", Value::str(agent)),
                (
                    "signals",
                    Value::obj(vec![
                        ("gen1_pass", Value::Bool(false)),
                        ("attempts", Value::int(1)),
                    ]),
                ),
                (
                    "failure_signatures",
                    Value::Array(vec![Value::obj(vec![
                        ("sig_hash", Value::str(sig_hash)),
                        ("failure_class", Value::str("deterministic_regression")),
                        ("error_key", Value::str(err_key)),
                        ("file_glob", Value::str("*")),
                    ])]),
                ),
            ])
        }
    };

    match call(tool, attach_route(payload, route_root, allow_home)) {
        CallOutcome::Ok(v) => Ok(shape_facade(
            Value::obj(vec![
                ("routed_to", Value::str(owner)),
                ("tool", Value::str(tool)),
                ("result", v),
            ]),
            verbose,
            "Pass verbose: true for full backend write response.",
        )),
        CallOutcome::Skipped(why) => Err(format!(
            "harness_remember routed ({scope}, {kind}) to `{tool}`, but `{owner}` is unavailable: {why}"
        )),
        CallOutcome::Error(why) => Err(format!("harness_remember via `{tool}` failed: {why}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn remember_routes_and_validates_payloads_for_each_real_backend() {
        assert_eq!(
            route_remember("repo", "decision"),
            ("relatum", "relatum_new")
        );
        assert_eq!(
            route_remember("session", "task"),
            ("libellus", "libellus_note")
        );
        assert_eq!(
            route_remember("cross_repo", "lesson"),
            ("mnema", "mnema_remember")
        );
        assert_eq!(
            route_remember("behavioral", "anti_pattern"),
            ("praxis", "praxis_ingest")
        );

        let seen: RefCell<Vec<(String, Value)>> = RefCell::new(Vec::new());
        let invoker = |tool: &str, args: Value| {
            seen.borrow_mut().push((tool.to_string(), args));
            CallOutcome::Ok(Value::obj(vec![("saved", Value::Bool(true))]))
        };
        for raw in [
            r#"{"scope":"repo","kind":"decision","title":"Use Velum v0.3!"}"#,
            r#"{"scope":"session","kind":"handoff","title":"Resume auth lane"}"#,
            r#"{"scope":"cross_repo","kind":"lesson","title":"Quote paths","body":"Spaces break"}"#,
            r#"{"scope":"behavioral","kind":"anti_pattern","title":"No localhost mocks"}"#,
        ] {
            run(&mh_json::parse(raw).unwrap(), None, false, &invoker).unwrap();
        }
        let calls = seen.borrow();
        assert_eq!(calls[0].0, "relatum_new");
        assert_eq!(
            calls[0].1.get("id").and_then(Value::as_str),
            Some("decision/use-velum-v0-3")
        );
        assert_eq!(calls[1].0, "libellus_note");
        assert_eq!(
            calls[1].1.get("kind").and_then(Value::as_str),
            Some("context")
        );
        assert_eq!(calls[2].0, "mnema_remember");
        assert!(calls[2].1.get("title").is_none());
        assert_eq!(calls[3].0, "praxis_ingest");
        assert!(calls[3].1.get("failure_signatures").is_some());
    }
}
