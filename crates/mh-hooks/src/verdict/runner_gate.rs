//! Chisel `runner-gate` P0 violation ingestion into the per-diff reviewer gate
//! (Idea 1.3 — Law G1 pre-AST suppression scan & default-off opt-in gate ban).

use super::chisel::field;
use super::git::{head_of, is_sha, main_root, resolve, top_of};
use super::store::{append_line, prune, save_verdict, verdict_file, waiver_for_diff, NEWS};
use super::{red_line, Ctx, Diff, Hit, Verdict};
use mh_json::Value;
use std::path::Path;

/// Tool name recorded on verdicts triggered by `chisel runner-gate`.
pub const TOOL: &str = "chisel_runner_gate";
const MAX_HITS: usize = 40;

/// Extract `P0` violations from a `chisel runner-gate --json` payload.
///
/// Returns `None` when the payload does not look like a `runner-gate` answer
/// (no `violations` array and no `status` field).
pub fn parse_violations(payload: &Value) -> Option<Vec<Hit>> {
    let violations = field(payload, "violations")?.as_array()?;
    let mut hits = Vec::new();
    for item in violations {
        let sev = item
            .get("severity")
            .and_then(Value::as_str)
            .unwrap_or("P0")
            .trim()
            .to_ascii_uppercase();
        if sev != "P0" {
            continue;
        }
        let file = item
            .get("file")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .replace('\\', "/");
        if file.is_empty() {
            continue;
        }
        let line = item.get("line").and_then(Value::as_i64).unwrap_or(1).max(1) as u64;
        let kind = item
            .get("rule_id")
            .or_else(|| item.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("runner_gate_p0")
            .trim()
            .to_string();
        let text = item
            .get("excerpt")
            .or_else(|| item.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        hits.push(Hit {
            file,
            line,
            kind,
            text,
        });
    }
    hits.sort_by(|a, b| (&a.file, a.line, &a.kind).cmp(&(&b.file, b.line, &b.kind)));
    hits.dedup();
    Some(hits)
}

fn arg<'a>(args: Option<&'a Value>, key: &str) -> Option<&'a str> {
    args?
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Record a `chisel_runner_gate` answer into the per-diff reviewer gate store.
///
/// Any `P0` violation turns the worktree's active diff RED so reviewers are
/// stopped until fixed or waived by a person at an interactive terminal.
pub fn record_answer(ctx: &Ctx, args: Option<&Value>, payload: &Value) -> Option<Verdict> {
    let mut hits = parse_violations(payload)?;
    let named = field(payload, "checkout")
        .or_else(|| field(payload, "worktree"))
        .or_else(|| field(payload, "project_root"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| arg(args, "worktree_root"))
        .or_else(|| arg(args, "project_root"))
        .or_else(|| arg(args, "project_dir"));
    let worktree = top_of(named.map_or(ctx.project, Path::new))?;
    let head = field(payload, "head")
        .or_else(|| field(payload, "head_commit"))
        .and_then(Value::as_str)
        .filter(|s| is_sha(s))
        .map(str::to_string)
        .or_else(|| head_of(ctx.run, &worktree))?;
    let base = field(payload, "base_commit")
        .or_else(|| field(payload, "base_ref"))
        .and_then(Value::as_str)
        .filter(|s| is_sha(s))
        .map(str::to_string)
        .or_else(|| {
            arg(args, "ref")
                .or_else(|| arg(args, "base"))
                .and_then(|r| resolve(ctx.run, &worktree, r))
        })
        .unwrap_or_else(|| head.clone());
    let diff = Diff {
        worktree,
        base,
        head,
    };
    let store = ctx.store_of(&diff.worktree)?;
    let more = hits.len().saturating_sub(MAX_HITS) as u64;
    hits.truncate(MAX_HITS);
    let verdict = Verdict {
        diff: diff.clone(),
        tool: TOOL.to_string(),
        at: ctx.now,
        hits,
        more,
        with_reason: 0,
        not_added: 0,
    };
    let before = std::fs::read_to_string(verdict_file(&store, &diff))
        .ok()
        .and_then(|t| mh_json::parse(t.trim()).ok())
        .and_then(|j| Verdict::from_value(&j));
    if !save_verdict(&store, &verdict) {
        return None;
    }
    ctx.note_repo(&main_root(&diff.worktree));
    let was_same = before.is_some_and(|b| b.hits == verdict.hits);
    if verdict.red() && !was_same && waiver_for_diff(&store, &diff).is_none() {
        append_line(&store.join(NEWS), &red_line(&verdict));
    }
    prune(ctx, &store);
    Some(verdict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_p0_runner_gate_violations() {
        let p = mh_json::parse(
            r#"{
                "schema_version": 1,
                "status": "fail",
                "violations": [
                    {"rule_id":"law-g1.default-off-opt-in-gate","severity":"P0","file":"scripts/test-all.sh","line":42,"excerpt":"WITH_DEEP_AUDIT=0"},
                    {"rule_id":"law-g1.note","severity":"P2","file":"scripts/info.sh","line":5,"excerpt":"hint"}
                ]
            }"#,
        )
        .unwrap();
        let hits = parse_violations(&p).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file, "scripts/test-all.sh");
        assert_eq!(hits[0].line, 42);
        assert_eq!(hits[0].kind, "law-g1.default-off-opt-in-gate");
    }
}
