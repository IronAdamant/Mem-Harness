//! `harness_code_impact` composite facade (`stele` + `wikifier` + `atlas` + `limes`).
//!
//! Fans out over installed code-intelligence backends to report symbol
//! references, file dependents, macro cross-modal impact & architectural
//! subgraphs (`atlas_cross_impact` + `atlas_query_subgraph`), and TCB/unsafe
//! blast radius in a single `<2 KB` compact payload (full under `verbose: true`).

use super::{
    attach_route, common_schema_props, format_snippet, shape_facade, BackendInvoker, CallOutcome,
    CODE_IMPACT_TOOL,
};
use mh_json::Value;

pub fn def() -> Value {
    let mut props = vec![
        (
            "symbol",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Symbol name for stele references, atlas cross-impact/subgraph, and limes taint.",
                    ),
                ),
            ]),
        ),
        (
            "path",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Repo-relative file path for wikifier dependents, atlas cross-impact/subgraph, and limes scan.",
                    ),
                ),
            ]),
        ),
        (
            "query",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Optional natural-language code query fallback for stele_search and atlas_query_subgraph.",
                    ),
                ),
            ]),
        ),
    ];
    props.extend(common_schema_props());
    Value::obj(vec![
        ("name", Value::str(CODE_IMPACT_TOOL)),
        (
            "description",
            Value::str(
                "One-shot code impact analysis across stele (references/search), wikifier (dependents), \
                 atlas (atlas_cross_impact & atlas_query_subgraph), and limes (TCB/unsafe taint). Params: symbol?, path?, query?, \
                 project_root?, verbose? (default false, <2 KB compact). Gracefully skips uninstalled backends.",
            ),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                ("properties", Value::obj(props)),
            ]),
        ),
        ("annotations", Value::obj(vec![("readOnlyHint", Value::Bool(true))])),
    ])
}

fn with_verbose(mut args: Value, verbose: bool) -> Value {
    if verbose {
        args.set("verbose", Value::Bool(true));
    }
    args
}

fn summarize_payload(v: &Value) -> Value {
    match v {
        Value::Object(obj) => {
            let mut out = Vec::new();
            for (k, val) in obj.iter().take(6) {
                match val {
                    Value::Array(a) => out.push((
                        k.clone(),
                        Value::Array(a.iter().take(5).map(summarize_payload).collect()),
                    )),
                    Value::Str(s) => {
                        out.push((k.clone(), Value::str(mh_core::text::summary(s, 180))))
                    }
                    other => out.push((k.clone(), other.clone())),
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().take(5).map(summarize_payload).collect()),
        Value::Str(s) => Value::str(mh_core::text::summary(s, 180)),
        other => other.clone(),
    }
}

fn record_outcome(
    sections: &mut Value,
    skipped: &mut Vec<Value>,
    errors: &mut Vec<Value>,
    verbose: bool,
    label: &str,
    outcome: CallOutcome,
) {
    match outcome {
        CallOutcome::Ok(v) => sections.set(label, if verbose { v } else { summarize_payload(&v) }),
        CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
            ("backend", Value::str(label)),
            ("reason", Value::str(why)),
        ])),
        CallOutcome::Error(why) => errors.push(Value::obj(vec![
            ("backend", Value::str(label)),
            ("error", Value::str(format_snippet(&why, 180, verbose))),
        ])),
    }
}

pub fn run(
    args: &Value,
    route_root: Option<&str>,
    allow_home: bool,
    call: &BackendInvoker<'_>,
) -> Result<Value, String> {
    let symbol = args
        .get("symbol")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let verbose = args
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    if symbol.is_none() && path.is_none() && query.is_none() {
        return Err(
            "harness_code_impact requires at least one of `symbol`, `path`, or `query`.".into(),
        );
    }

    let mut sections = Value::obj(vec![]);
    let mut skipped: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    // 1. Stele: symbol references or semantic query search.
    if let Some(sym) = symbol {
        let a = attach_route(
            with_verbose(Value::obj(vec![("symbol", Value::str(sym))]), verbose),
            route_root,
            allow_home,
        );
        record_outcome(
            &mut sections,
            &mut skipped,
            &mut errors,
            verbose,
            "stele",
            call("stele_find_references", a),
        );
    } else if let Some(q) = query {
        let a = attach_route(
            with_verbose(Value::obj(vec![("query", Value::str(q))]), verbose),
            route_root,
            allow_home,
        );
        record_outcome(
            &mut sections,
            &mut skipped,
            &mut errors,
            verbose,
            "stele",
            call("stele_search", a),
        );
    }

    // 2. Wikifier: file dependents.
    if let Some(p) = path {
        let a = attach_route(
            with_verbose(Value::obj(vec![("path", Value::str(p))]), verbose),
            route_root,
            allow_home,
        );
        record_outcome(
            &mut sections,
            &mut skipped,
            &mut errors,
            verbose,
            "wikifier",
            call("wikifier_get_dependents", a),
        );
    }

    // 3. Atlas: non-overlapping Mem-Harness architectural tools
    //    (`atlas_cross_impact` + `atlas_query_subgraph`, never forbidden `atlas_callers`).
    if let Some(target) = symbol.or(path) {
        let cross_args = attach_route(
            with_verbose(Value::obj(vec![("target", Value::str(target))]), verbose),
            route_root,
            allow_home,
        );
        match call("atlas_cross_impact", cross_args) {
            CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
                ("backend", Value::str("atlas")),
                ("reason", Value::str(why)),
            ])),
            cross_res => {
                let sub_args = attach_route(
                    with_verbose(Value::obj(vec![("query", Value::str(target))]), verbose),
                    route_root,
                    allow_home,
                );
                let sub_res = call("atlas_query_subgraph", sub_args);
                let mut atlas_obj = Value::obj(vec![]);
                let mut any_ok = false;
                for (sub_label, field, res) in [
                    ("atlas_cross_impact", "cross_impact", cross_res),
                    ("atlas_query_subgraph", "subgraph", sub_res),
                ] {
                    match res {
                        CallOutcome::Ok(v) => {
                            atlas_obj.set(field, if verbose { v } else { summarize_payload(&v) });
                            any_ok = true;
                        }
                        CallOutcome::Error(why) => errors.push(Value::obj(vec![
                            ("backend", Value::str(sub_label)),
                            ("error", Value::str(format_snippet(&why, 180, verbose))),
                        ])),
                        CallOutcome::Skipped(_) => {}
                    }
                }
                if any_ok {
                    sections.set("atlas", atlas_obj);
                }
            }
        }
    } else if let Some(q) = query {
        let a = attach_route(
            with_verbose(Value::obj(vec![("query", Value::str(q))]), verbose),
            route_root,
            allow_home,
        );
        record_outcome(
            &mut sections,
            &mut skipped,
            &mut errors,
            verbose,
            "atlas",
            call("atlas_query_subgraph", a),
        );
    }

    // 4. Limes (optional Phase 5): TCB/unsafe taint blast radius.
    if let Some(sym) = symbol {
        let a = attach_route(
            with_verbose(Value::obj(vec![("symbol", Value::str(sym))]), verbose),
            route_root,
            allow_home,
        );
        record_outcome(
            &mut sections,
            &mut skipped,
            &mut errors,
            verbose,
            "limes",
            call("limes_taint", a),
        );
    } else if path.is_some() {
        let a = attach_route(
            with_verbose(Value::obj(vec![]), verbose),
            route_root,
            allow_home,
        );
        record_outcome(
            &mut sections,
            &mut skipped,
            &mut errors,
            verbose,
            "limes",
            call("limes_scan", a),
        );
    }

    let mut out = Value::obj(vec![
        (
            "project_root",
            route_root.map(Value::str).unwrap_or(Value::Null),
        ),
        ("results", sections),
    ]);
    if !skipped.is_empty() {
        out.set("skipped", Value::Array(skipped));
    }
    if !errors.is_empty() {
        out.set("errors", Value::Array(errors));
    }
    Ok(shape_facade(
        out,
        verbose,
        "Pass verbose: true or call stele_*/wikifier_*/atlas_*/limes_* directly for full detail.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn atlas_uses_cross_impact_and_query_subgraph_never_forbidden_overlap_tools() {
        let seen: RefCell<Vec<(String, Value)>> = RefCell::new(Vec::new());
        let invoker = |tool: &str, args: Value| {
            seen.borrow_mut().push((tool.to_string(), args));
            CallOutcome::Ok(Value::obj(vec![("nodes", Value::Array(vec![]))]))
        };
        let _ = run(
            &mh_json::parse(r#"{"symbol":"verify_jwt"}"#).unwrap(),
            None,
            false,
            &invoker,
        )
        .unwrap();
        let calls = seen.borrow();
        assert!(calls.iter().any(|(t, a)| t == "atlas_cross_impact"
            && a.get("target").and_then(Value::as_str) == Some("verify_jwt")));
        assert!(calls.iter().any(|(t, a)| t == "atlas_query_subgraph"
            && a.get("query").and_then(Value::as_str) == Some("verify_jwt")));
        assert!(!calls
            .iter()
            .any(|(t, _)| t == "atlas_callers" || t == "atlas_trace"));
        drop(calls);

        seen.borrow_mut().clear();
        let _ = run(
            &mh_json::parse(r#"{"path":"src/auth.rs"}"#).unwrap(),
            None,
            false,
            &invoker,
        )
        .unwrap();
        let calls = seen.borrow();
        assert!(calls.iter().any(|(t, a)| t == "atlas_cross_impact"
            && a.get("target").and_then(Value::as_str) == Some("src/auth.rs")));
        assert!(calls.iter().any(|(t, a)| t == "atlas_query_subgraph"
            && a.get("query").and_then(Value::as_str) == Some("src/auth.rs")));
        assert!(!calls
            .iter()
            .any(|(t, _)| t == "atlas_callers" || t == "atlas_trace"));
    }
}
