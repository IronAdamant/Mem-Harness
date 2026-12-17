//! Display, status, news, waivers, and unit tests for the per-diff reviewer gate.

use super::git::{head_of, resolve, short, show_path, top_of};
use super::store::{
    append_line, prune, stands, verdicts, waiver_file_for_diff, waiver_matches, waivers,
    write_whole, NEWS,
};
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
        &waiver_file_for_diff(&store, &w.diff),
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
        .find(|v| waiver_matches(&w, &v.diff) && v.red());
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
            let is_waived = waived.iter().any(|w| waiver_matches(w, &v.diff));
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
/// Stale `Reviewer gate RED` notices whose diff is no longer standing red
/// (HEAD moved, fixed to green, or waived) are dropped before delivery.
pub fn take_news(ctx: &Ctx) -> Vec<String> {
    let mut raw = Vec::new();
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
        raw.extend(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string),
        );
    }
    const RED_PREFIX: &str = "- Reviewer gate RED for ";
    if !raw.iter().any(|l| l.starts_with(RED_PREFIX)) {
        return raw;
    }
    let live = listing(ctx, false);
    raw.into_iter()
        .filter(|line| {
            if !line.starts_with(RED_PREFIX) {
                return true;
            }
            live.red
                .iter()
                .any(|v| line.starts_with(&format!("{RED_PREFIX}{}:", v.diff.label())))
        })
        .collect()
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

    #[test]
    fn uncommitted_suppressions_at_base_eq_head_turn_red_and_stale_news_drops_after_fix() {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root =
            std::env::temp_dir().join(format!("mh-verdict-uncomm-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let main_repo = root.join("repo");
        let wt_a = root.join("wtA");
        let harness = root.join("harness");
        std::fs::create_dir_all(&main_repo).unwrap();

        let git = |cwd: &Path, args: &[&str]| -> String {
            let out = std::process::Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed", args);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&main_repo, &["init"]);
        git(&main_repo, &["config", "user.email", "t@t"]);
        git(&main_repo, &["config", "user.name", "t"]);
        std::fs::write(main_repo.join("lib.rs"), "pub fn f() {}\n").unwrap();
        git(&main_repo, &["add", "."]);
        git(&main_repo, &["commit", "-m", "init"]);
        let base = git(&main_repo, &["rev-parse", "HEAD"]);

        let wt_s = wt_a.to_string_lossy().replace('\\', "/");
        git(&main_repo, &["worktree", "add", "-b", "lane-a", &wt_s]);
        let wt_b = root.join("wtB");
        let wt_b_s = wt_b.to_string_lossy().replace('\\', "/");
        git(&main_repo, &["worktree", "add", "-b", "lane-b", &wt_b_s]);

        // Uncommitted suppression while wtA is still at base (base == head),
        // while sibling wtB sits at the exact same HEAD cleanly.
        std::fs::write(
            wt_a.join("lib.rs"),
            "#[allow(dead_code)]\nfn dead() {}\n#[ignore]\n#[test]\nfn t() {}\n",
        )
        .unwrap();

        let ctx = Ctx {
            project: &main_repo,
            harness: Some(&harness),
            run: &crate::run_command,
            now: 1_700_000_000,
        };
        let payload = obj(&format!(
            r##"{{"checkout":"{wt_s}","base_ref":"{base}","head":"{base}","suppressions":[{{"file":"lib.rs","line":1,"kind":"lint_allow","text":"#[allow(dead_code)]"}},{{"file":"lib.rs","line":3,"kind":"test_skip","text":"#[ignore]"}}]}}"##
        ));
        let v = record_answer(&ctx, None, &payload).expect("verdict recorded");
        assert!(
            v.red(),
            "uncommitted suppressions at base==head must be RED: {v:?}"
        );
        assert_eq!(v.hits.len(), 2, "{v:?}");
        assert_eq!(v.not_added, 0, "{v:?}");
        assert_eq!(listing(&ctx, false).red.len(), 1);

        // Critic on wtA (same base..head) MUST be RED; critic on clean sibling wtB
        // at the exact same HEAD MUST NOT inherit wtA's RED verdict.
        let mut cfg = mh_core::Config::builtin();
        cfg.backends.clear();
        let prompt_a = format!("Review `{wt_s}` ({base}..{base})");
        let prompt_b = format!("Review `{wt_b_s}` ({base}..{base})");
        assert!(
            matches!(
                for_reviewer(&ctx, &cfg, &prompt_a, Some(&wt_a)),
                Outcome::Red(_)
            ),
            "wtA reviewer must be stopped by wtA's RED verdict"
        );
        assert!(
            !matches!(
                for_reviewer(&ctx, &cfg, &prompt_b, Some(&wt_b)),
                Outcome::Red(_)
            ),
            "clean sibling wtB at same HEAD must NOT be stopped by wtA's RED verdict"
        );

        // Waiving wtA's uncommitted base==head diff must NOT waive wtB at the same HEAD.
        let _ = waive(&ctx, &wt_a, &base, &base, "ok on wtA", "alice").unwrap();
        assert!(matches!(
            for_reviewer(&ctx, &cfg, &prompt_a, Some(&wt_a)),
            Outcome::Waived(_)
        ));
        assert!(!matches!(
            for_reviewer(&ctx, &cfg, &prompt_b, Some(&wt_b)),
            Outcome::Waived(_)
        ));
        // Draining news after waiver drops the now-waived RED line and keeps the waiver line.
        let news_after_waive = take_news(&ctx);
        assert!(
            !news_after_waive
                .iter()
                .any(|l| l.contains("Reviewer gate RED")),
            "waived RED notice must be dropped: {news_after_waive:?}"
        );

        // Record uncommitted RED on wtB, then fix & commit on wtB (moving HEAD) without draining news.
        std::fs::write(wt_b.join("lib.rs"), "#[ignore]\n#[test]\nfn t2() {}\n").unwrap();
        let payload_b = obj(&format!(
            r##"{{"checkout":"{wt_b_s}","base_ref":"{base}","head":"{base}","suppressions":[{{"file":"lib.rs","line":1,"kind":"test_skip","text":"#[ignore]"}}]}}"##
        ));
        assert!(record_answer(&ctx, None, &payload_b).unwrap().red());
        std::fs::write(wt_b.join("lib.rs"), "pub fn f() -> u32 { 1 }\n").unwrap();
        git(&wt_b, &["add", "."]);
        git(&wt_b, &["commit", "-m", "fix"]);

        // Queued stale RED notice must be dropped by take_news because wtB HEAD moved.
        let news = take_news(&ctx);
        assert!(
            news.is_empty(),
            "stale Reviewer gate RED notice must be dropped after HEAD moves: {news:?}"
        );
        assert!(listing(&ctx, false).red.is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }
}
