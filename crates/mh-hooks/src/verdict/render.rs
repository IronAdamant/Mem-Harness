//! Display, status, news, waivers, and unit tests for the per-diff reviewer gate.

use super::git::{head_of, resolve, short, show_path, top_of};
use super::store::{append_line, prune, stands, verdicts, waiver_file, waivers, write_whole, NEWS};
use super::{Ctx, Diff, Verdict, Waiver};
use mh_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// The command a person runs to waive `diff`.
pub fn waive_command(diff: &Diff) -> String {
    format!(
        "mem-harness gate waive --worktree \"{}\" --base {} --head {} --reason \"<why>\"",
        show_path(&diff.worktree),
        short(&diff.base),
        short(&diff.head)
    )
}

/// Keep a person's waiver of the diff `base..head` in `worktree`.
pub fn waive(
    ctx: &Ctx,
    worktree: &Path,
    base: &str,
    head: &str,
    reason: &str,
    by: &str,
) -> Result<(Waiver, Option<Verdict>), String> {
    let reason = mh_core::text::flat(reason);
    if reason.trim().is_empty() {
        return Err("--reason is empty: say why this diff may be reviewed as it is".into());
    }
    let top = top_of(worktree)
        .ok_or_else(|| format!("{} is not inside a git worktree", worktree.display()))?;
    let resolve_or = |rev: &str, flag: &str| {
        resolve(ctx.run, &top, rev)
            .ok_or_else(|| format!("{flag} {rev:?} names no commit in {}", show_path(&top)))
    };
    let base = resolve_or(base, "--base")?;
    let head = resolve_or(head, "--head")?;
    let now_at = head_of(ctx.run, &top);
    if now_at.as_deref() != Some(head.as_str()) {
        return Err(format!(
            "{} is at {}, not at {}: a verdict for a head that has moved is void and stops nobody, so there is nothing to waive",
            show_path(&top),
            now_at.as_deref().map_or("no commit", short),
            short(&head)
        ));
    }
    let store = ctx
        .store_of(&top)
        .ok_or("no home folder to keep the waiver in; set HOME (USERPROFILE on Windows) or MEM_HARNESS_DATA_DIR")?;
    let w = Waiver {
        diff: Diff {
            worktree: top,
            base,
            head,
        },
        reason: reason.trim().to_string(),
        at: ctx.now,
        by: by.trim().to_string(),
    };
    write_whole(
        &waiver_file(&store, &w.diff.base, &w.diff.head),
        &(w.to_value().to_json() + "\n"),
    )?;
    append_line(
        &store.join(NEWS),
        &format!(
            "- Reviewer gate: {}. A reviewer of this diff starts now.",
            w.line()
        ),
    );
    let covered = verdicts(&store)
        .into_iter()
        .find(|v| v.diff.base == w.diff.base && v.diff.head == w.diff.head && v.red());
    Ok((w, covered))
}

/// The line for one red verdict.
pub fn red_line(v: &Verdict) -> String {
    format!(
        "- Reviewer gate RED for {}: {}. A reviewer started on this diff is stopped. It clears when the lines are removed or given a reason and committed (a new head is a new diff), or when a person runs `{}` in a terminal.",
        v.diff.label(),
        v.evidence(),
        waive_command(&v.diff)
    )
}

/// Everything the gate holds for this project's repositories.
#[derive(Debug, Default)]
pub struct Listing {
    pub red: Vec<Verdict>,
    pub green: Vec<Verdict>,
    pub waivers: Vec<Waiver>,
    pub past_waivers: Vec<Waiver>,
}

/// Read the gate folders of `ctx`'s repositories. Void verdicts are left out.
pub fn listing(ctx: &Ctx, tidy: bool) -> Listing {
    let mut out = Listing::default();
    let mut heads = BTreeMap::new();
    for store in ctx.stores() {
        if tidy {
            prune(ctx, &store);
        }
        let waived = waivers(&store);
        for v in verdicts(&store) {
            if !stands(ctx.run, &v.diff, &mut heads) {
                continue;
            }
            let is_waived = waived
                .iter()
                .any(|w| w.diff.base == v.diff.base && w.diff.head == v.diff.head);
            if v.red() && !is_waived {
                out.red.push(v);
            } else if !v.red() {
                out.green.push(v);
            }
        }
        for w in waived {
            if stands(ctx.run, &w.diff, &mut heads) {
                out.waivers.push(w);
            } else {
                out.past_waivers.push(w);
            }
        }
    }
    out
}

/// The brief's lines: one for each standing red verdict and each standing waiver.
pub fn brief_lines(ctx: &Ctx) -> Vec<String> {
    let l = listing(ctx, false);
    l.red
        .iter()
        .map(red_line)
        .chain(
            l.waivers
                .iter()
                .map(|w| format!("- Reviewer gate waived: {}.", w.line())),
        )
        .collect()
}

/// `harness_status`'s `gate` value.
pub fn status_value(ctx: &Ctx) -> Value {
    let l = listing(ctx, false);
    let lines = |v: Vec<String>| Value::Array(v.into_iter().map(Value::str).collect());
    Value::obj(vec![
        (
            "red",
            lines(
                l.red
                    .iter()
                    .map(|v| format!("{}: {}", v.diff.label(), v.evidence()))
                    .collect(),
            ),
        ),
        ("waivers", lines(l.waivers.iter().map(Waiver::line).collect())),
        ("green", Value::int(l.green.len() as i64)),
        (
            "note",
            Value::str("a verdict belongs to one diff (worktree base..head) and stops only a reviewer whose prompt names that range; `mem-harness gate status` lists the evidence; only a person can waive (`mem-harness gate waive`)"),
        ),
    ])
}

/// Lines queued for the lead (a verdict turned red, a person waived a diff).
pub fn take_news(ctx: &Ctx) -> Vec<String> {
    let mut out = Vec::new();
    for store in ctx.stores() {
        let file = store.join(NEWS);
        if !file.exists() {
            continue;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let taken = store.join(format!("{}.{}-{nanos}", NEWS, std::process::id()));
        if std::fs::rename(&file, &taken).is_err() {
            continue;
        }
        let text = std::fs::read_to_string(&taken).unwrap_or_default();
        let _ = std::fs::remove_file(&taken);
        out.extend(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string),
        );
    }
    out
}

/// Queue a line for the lead in the project's own gate folder.
pub fn tell(ctx: &Ctx, line: &str) {
    if let Some(store) = ctx.stores().first() {
        append_line(&store.join(NEWS), line);
    }
}

#[cfg(test)]
mod tests {
    use super::super::chisel::has_reason;
    use super::super::git::{paths_in, ranges_in};
    use super::super::*;

    fn obj(text: &str) -> Value {
        mh_json::parse(text).unwrap()
    }

    #[test]
    fn an_iterators_skip_in_the_old_shape_is_not_a_suppression() {
        let p = obj(r#"{"suppressions":[
            {"file":"a.rs","line":1,"pattern":".skip(","snippet":"p.regions.iter().skip(1)"},
            {"file":"a.rs","line":2,"pattern":".skip(","snippet":"zs.iter().enumerate().skip(from)"},
            {"file":"a.rs","line":3,"pattern":".skip(","snippet":"t.iter().skip(inside).all(|x| x)"},
            {"file":"a.rs","line":4,"pattern":".skip(","snippet":"std::env::args().skip(1).collect()"},
            {"file":"a.rs","line":5,"pattern":".skip(","snippet":"args.skip(1)"}]}"#);
        let rep = reported(&p).unwrap();
        assert!(rep.red.is_empty(), "{rep:?}");
        assert_eq!(rep.not_suppressions, 5);
    }

    #[test]
    fn the_old_shape_sorts_test_skips_and_allows() {
        let p = obj(r##"{"result":{"suppressions":[
            {"file":"t.js","line":1,"pattern":".skip(","snippet":"it.skip('adds', () => {})"},
            {"file":"t.js","line":2,"pattern":".skip(","snippet":"test.describe.skip('group', () => {})"},
            {"file":"a.rs","line":3,"pattern":"#[ignore]","snippet":"#[ignore]"},
            {"file":"a.rs","line":4,"pattern":"#[allow(","snippet":"#[allow(dead_code, reason = \"used by the bench\")]"},
            {"file":"a.rs","line":5,"pattern":"#[allow(","snippet":"#[allow(dead_code)]"},
            {"file":"a.rs","line":6,"pattern":"#[allow(","snippet":"#[allow("},
            {"file":"a.py","line":7,"pattern":"# noqa","snippet":"import os  # noqa"}]}}"##);
        let rep = reported(&p).unwrap();
        let kinds: Vec<(&str, u64)> = rep.red.iter().map(|h| (h.kind.as_str(), h.line)).collect();
        assert_eq!(
            kinds,
            [
                ("test_skip", 1),
                ("test_skip", 2),
                ("test_skip", 3),
                ("lint_allow", 5),
                ("lint_comment", 7)
            ]
        );
        assert_eq!(rep.with_reason, 1);
        assert_eq!(rep.open_allows.len(), 1);
        assert_eq!(rep.open_allows[0].line, 6);
    }

    #[test]
    fn the_new_shape_is_red_on_suppressions_only() {
        let p = obj(
            r##"{"suppressions":[{"file":"src/a.rs","line":9,"kind":"test_skip","text":"#[ignore]"}],
            "allows_with_reason":[{"file":"src/a.rs","line":3,"kind":"lint_allow","text":"#[allow(dead_code, reason = \"x\")]"}]}"##,
        );
        let rep = reported(&p).unwrap();
        assert_eq!(rep.red.len(), 1);
        assert_eq!(rep.red[0].kind, "test_skip");
        assert_eq!(rep.with_reason, 1);
        assert!(reported(&obj(r#"{"error":"no data"}"#)).is_none());
    }

    #[test]
    fn an_answer_from_a_map_behind_head_is_marked() {
        assert!(from_old_map(&obj(
            r#"{"suppressions":[],"behind_commits":3}"#
        )));
        assert!(from_old_map(&obj(
            r#"{"suppressions":[],"map_age":"analysed at aaa; this answer is from the old map"}"#
        )));
        assert!(!from_old_map(&obj(
            r#"{"suppressions":[],"behind_commits":0}"#
        )));
        assert!(!from_old_map(&obj(r#"{"suppressions":[]}"#)));
    }

    #[test]
    fn ranges_are_read_and_line_numbers_are_not() {
        let text = "Review `C:/lane` (d14ced2d..e9ebf98b). See lines 1107..1131 and ..\\COMMON.md, then main...feature/x.";
        assert_eq!(
            ranges_in(text),
            [
                ("d14ced2d".to_string(), "e9ebf98b".to_string(), false),
                ("main".to_string(), "feature/x".to_string(), true)
            ]
        );
        assert!(ranges_in("no range here; a/b and x.y only").is_empty());
        assert!(ranges_in("--upload-pack=x..y").is_empty());
    }

    #[test]
    fn a_reason_is_a_word_followed_by_an_equals_sign() {
        assert!(has_reason(
            r#"#[allow(dead_code, reason = "kept for the bench")]"#
        ));
        assert!(has_reason(r#"#[expect(unused,reason="x")]"#));
        assert!(!has_reason("#[allow(clippy::unreasonable)]"));
        assert!(!has_reason("#[allow(dead_code)] // no reason given"));
    }

    #[test]
    fn paths_with_spaces_are_found_whole() {
        let dir = std::env::temp_dir().join(format!("mh verdict paths {}", std::process::id()));
        let inner = dir.join("lane one");
        std::fs::create_dir_all(&inner).unwrap();
        let text = format!(
            "Review the lane in {} and report. Brief: `{}`.",
            inner.display(),
            dir.display()
        );
        let found = paths_in(&text);
        assert_eq!(found, [inner.clone(), dir.clone()], "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
