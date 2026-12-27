//! `harness_recall` composite hybrid memory search facade.
//!
//! Fans out over installed memory stores (`relatum_ls` + `libellus_ls` +
//! `mnema_recall` + `praxis_select` + `adsertio_view`), applies client-side
//! query filtering for listing tools (`ls`/`view`), deduplicates hits, ranks
//! by term relevance, and returns `<2 KB` compact output by default.

use super::{
    attach_route, common_schema_props, format_snippet, shape_facade, BackendInvoker, CallOutcome,
    RECALL_TOOL,
};
use mh_json::Value;
use std::collections::HashSet;

pub fn def() -> Value {
    let mut props = vec![
        (
            "query",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str("Search query across rules, notes, lessons, and claims."),
                ),
            ]),
        ),
        (
            "scope",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Optional filter: all | repo | session | cross_repo | claims (default all).",
                    ),
                ),
            ]),
        ),
        (
            "limit",
            Value::obj(vec![
                ("type", Value::str("integer")),
                ("description", Value::str("Max deduplicated hits returned (default 8).")),
            ]),
        ),
        (
            "agent",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str("Optional agent name for libellus_ls (default main)."),
                ),
            ]),
        ),
    ];
    props.extend(common_schema_props());
    Value::obj(vec![
        ("name", Value::str(RECALL_TOOL)),
        (
            "description",
            Value::str(
                "Hybrid deduplicated recall across installed memory stores (relatum_ls, libellus_ls, mnema_recall, praxis_select, adsertio_view). \
                 Params: query, scope? (all|repo|session|cross_repo|claims), limit? (default 8), agent?, project_root?, verbose?.",
            ),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                ("properties", Value::obj(props)),
                ("required", Value::Array(vec![Value::str("query")])),
            ]),
        ),
        ("annotations", Value::obj(vec![("readOnlyHint", Value::Bool(true))])),
    ])
}

fn query_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = query
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() >= 2)
        .collect();
    terms.sort();
    terms.dedup();
    if terms.is_empty() {
        let low = query.trim().to_ascii_lowercase();
        if !low.is_empty() {
            terms.push(low);
        }
    }
    terms
}

fn match_score(item: &Value, title: &str, query_low: &str, terms: &[String]) -> usize {
    let mut hay = title.to_ascii_lowercase();
    for field in ["id", "body", "kind", "statement", "lesson", "content"] {
        if let Some(s) = item.get(field).and_then(Value::as_str) {
            hay.push(' ');
            hay.push_str(&s.to_ascii_lowercase());
        }
    }
    if let Some(tags) = item.get("tags").and_then(Value::as_array) {
        for tag in tags.iter().filter_map(Value::as_str) {
            hay.push(' ');
            hay.push_str(&tag.to_ascii_lowercase());
        }
    }
    let mut score = terms.iter().filter(|t| hay.contains(t.as_str())).count();
    if !query_low.is_empty() && hay.contains(query_low) {
        score += 2;
    }
    score
}

struct CollectCtx<'a> {
    query_low: &'a str,
    terms: &'a [String],
    verbose: bool,
}

fn collect_hits(
    source: &str,
    v: &Value,
    ctx: &CollectCtx<'_>,
    client_filter: bool,
    seen: &mut HashSet<String>,
    hits: &mut Vec<(usize, Value)>,
) {
    let root = v.get("result").unwrap_or(v);
    let mut slices: Vec<&[Value]> = Vec::new();
    if let Some(arr) = root.as_array() {
        slices.push(arr);
    }
    for key in [
        "hits",
        "results",
        "memories",
        "notes",
        "items",
        "claims",
        "lessons",
        "candidates",
    ] {
        if let Some(arr) = root.get(key).and_then(Value::as_array) {
            slices.push(arr);
        }
    }
    for items in slices {
        for item in items {
            let raw_title = item
                .get("summary")
                .or_else(|| item.get("title"))
                .or_else(|| item.get("statement"))
                .or_else(|| item.get("lesson"))
                .or_else(|| item.get("content"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if raw_title.is_empty() {
                continue;
            }
            // C1-E2E-8: strip flattened YAML frontmatter from `mnema` live:*
            // sibling hits and deduplicate on the normalized recall key.
            let title = mh_core::redact::normalize_recall_summary(raw_title);
            if title.is_empty() {
                continue;
            }
            let score = match_score(item, &title, ctx.query_low, ctx.terms);
            if client_filter && score == 0 {
                continue;
            }
            let dedup_key = mh_core::redact::recall_dedup_key(&title);
            if dedup_key.is_empty() || !seen.insert(dedup_key) {
                continue;
            }
            let id = item.get("id").and_then(Value::as_str).unwrap_or("").trim();
            let mut entry = Value::obj(vec![
                ("source", Value::str(source)),
                (
                    "summary",
                    Value::str(format_snippet(&title, 180, ctx.verbose)),
                ),
            ]);
            if !id.is_empty() {
                entry.set("id", Value::str(id));
            }
            hits.push((score.max(1), entry));
        }
    }
}

pub fn run(
    args: &Value,
    route_root: Option<&str>,
    allow_home: bool,
    call: &BackendInvoker<'_>,
) -> Result<Value, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("harness_recall requires a non-empty `query`.")?;
    let scope = match args.get("scope") {
        None | Some(Value::Null) => "all".to_string(),
        Some(Value::Str(s)) => {
            let low = s.trim().to_ascii_lowercase();
            let norm = if low == "cross-repo" {
                "cross_repo".to_string()
            } else {
                low
            };
            if !matches!(
                norm.as_str(),
                "all" | "repo" | "session" | "cross_repo" | "claims"
            ) {
                return Err(format!(
                    "harness_recall: invalid `scope` '{}' (expected all | repo | session | cross_repo | claims)",
                    mh_core::text::summary(s.trim(), 256)
                ));
            }
            norm
        }
        Some(_) => return Err("harness_recall: `scope` must be a string.".to_string()),
    };
    let limit = match args.get("limit") {
        None | Some(Value::Null) => 8usize,
        Some(v) => {
            let Some(n) = v.as_i64() else {
                return Err("harness_recall: `limit` must be a positive integer.".to_string());
            };
            if n < 1 {
                return Err(format!("harness_recall: `limit` must be >= 1 (got {n})."));
            }
            n.min(30) as usize
        }
    };
    let agent = args.get("agent").and_then(Value::as_str).unwrap_or("main");
    let verbose = args
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let query_low = query.to_ascii_lowercase();
    let terms = query_terms(query);
    let collect_ctx = CollectCtx {
        query_low: &query_low,
        terms: &terms,
        verbose,
    };
    let mut hits: Vec<(usize, Value)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut skipped: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    let mut query_one = |src: &str, tool: &str, mut q_args: Value, client_filter: bool| {
        if verbose && q_args.get("verbose").is_none() {
            q_args.set("verbose", Value::Bool(true));
        }
        match call(tool, attach_route(q_args, route_root, allow_home)) {
            CallOutcome::Ok(v) => {
                collect_hits(src, &v, &collect_ctx, client_filter, &mut seen, &mut hits)
            }
            CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
                ("backend", Value::str(src)),
                ("reason", Value::str(why)),
            ])),
            // Cold repos without `.swarmnotes/` are not an error on recall; treat as 0 hits.
            CallOutcome::Error(why)
                if src == "relatum"
                    && (why.to_ascii_lowercase().contains("no .swarmnotes")
                        || why.to_ascii_lowercase().contains("not initialized")) => {}
            // C1-CB-5: surface crashed/corrupt backend errors instead of dropping them.
            CallOutcome::Error(why) => errors.push(Value::obj(vec![
                ("backend", Value::str(src)),
                ("error", Value::str(format_snippet(&why, 180, verbose))),
            ])),
        }
    };

    if matches!(scope.as_str(), "all" | "repo") {
        query_one(
            "relatum",
            "relatum_ls",
            Value::obj(vec![("include_bodies", Value::Bool(verbose))]),
            true,
        );
    }
    if matches!(scope.as_str(), "all" | "session") {
        query_one(
            "libellus",
            "libellus_ls",
            Value::obj(vec![("agent", Value::str(agent))]),
            true,
        );
    }
    if matches!(scope.as_str(), "all" | "cross_repo") {
        query_one(
            "mnema",
            "mnema_recall",
            Value::obj(vec![
                ("query", Value::str(query)),
                ("limit", Value::int(limit as i64)),
            ]),
            false,
        );
        query_one(
            "praxis",
            "praxis_select",
            Value::obj(vec![("task", Value::str(query))]),
            false,
        );
    }
    if matches!(scope.as_str(), "all" | "claims") {
        query_one(
            "adsertio",
            "adsertio_view",
            Value::obj(vec![("compact", Value::Bool(!verbose))]),
            true,
        );
    }

    hits.sort_by_key(|a| std::cmp::Reverse(a.0));
    let total = hits.len();
    let ranked: Vec<Value> = hits.into_iter().take(limit).map(|(_, v)| v).collect();
    let mut out = Value::obj(vec![
        ("query", Value::str(query)),
        ("total_hits", Value::int(total as i64)),
        ("hits", Value::Array(ranked)),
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
        "Pass verbose: true or query relatum_*/libellus_*/mnema_*/praxis_*/adsertio_* directly for full bodies.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_filters_ls_view_client_side_and_deduplicates_hits() {
        let invoker = |tool: &str, _: Value| {
            match tool {
            "relatum_ls" => CallOutcome::Ok(
                mh_json::parse(
                    r#"{"notes":[{"id":"r1","summary":"Keep zero deps"},{"id":"r2","summary":"Unrelated UI note"}]}"#,
                )
                .unwrap(),
            ),
            "libellus_ls" => CallOutcome::Ok(
                mh_json::parse(r#"{"notes":[{"id":"l1","summary":"Zero deps lockfile check"}]}"#)
                    .unwrap(),
            ),
            "adsertio_view" => CallOutcome::Ok(
                mh_json::parse(
                    r#"{"claims":[{"id":"c1","summary":"Verify zero deps"},{"id":"c2","summary":"Other claim"}]}"#,
                )
                .unwrap(),
            ),
            "mnema_recall" => CallOutcome::Ok(
                mh_json::parse(
                    r#"{"hits":[{"id":"m1","title":"Keep zero deps"},{"id":"m2","title":"Unique cross-repo deps lesson"}]}"#,
                )
                .unwrap(),
            ),
            _ => CallOutcome::Skipped("not installed".into()),
        }
        };
        let res = run(
            &mh_json::parse(r#"{"query":"zero deps"}"#).unwrap(),
            None,
            false,
            &invoker,
        )
        .unwrap();
        let hits = res.get("hits").and_then(Value::as_array).unwrap();
        assert_eq!(hits.len(), 4, "{res:?}");
        let raw = res.to_json();
        assert!(!raw.contains("Unrelated UI note") && !raw.contains("Other claim"));
    }
}
