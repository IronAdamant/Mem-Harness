//! The reviewer gate's verdicts: each belongs to one diff (worktree, base, head).
//!
//! A verdict says whether that diff adds suppressions (a skipped test, a lint
//! allow with no reason, a lint-silencing comment, a hook bypass, a secret-scan
//! allow). Its evidence is Chisel's `diff_impact` answer for that worktree, and
//! every line Chisel reports is checked against `git diff base head` before it
//! counts: what the committed diff does not add is dropped.

pub mod chisel;
pub mod git;
pub mod render;
pub mod runner_gate;
pub mod store;

pub use chisel::{from_old_map, reported, Reported};
pub use git::{head_of, main_root, named_diff, plain_rev, resolve, same_path, show_path, top_of};
pub use render::{
    brief_lines, listing, red_line, status_value, take_news, tell, waive, waive_command, Listing,
};
pub use store::{
    drop_legacy_gate_file, is_record_path, store_dir, verdicts, waiver_for, waiver_for_diff,
    waivers,
};

use crate::brief::Runner;
use chisel::{confirm, field, files_of};
use git::{added_lines, is_ancestor, is_sha, merge_base, short};
use mh_core::Config;
use mh_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use store::{append_line, prune, save_verdict, stands, verdict_file};

/// The tool whose answer is a verdict's evidence.
pub const TOOL: &str = "chisel_diff_impact";

/// The folder of the gate's records inside a harness folder.
pub const DIR: &str = "gate";

const MAX_HITS: usize = 40;

/// One added line that suppresses a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Path from the repository root, `/`-separated.
    pub file: String,
    /// 1-based line in the file at the head commit.
    pub line: u64,
    /// `test_skip`, `lint_allow`, `lint_comment`, `hook_bypass`, `secret_scan_allow`.
    pub kind: String,
    /// The line's text, one line.
    pub text: String,
}

impl Hit {
    fn to_value(&self) -> Value {
        Value::obj(vec![
            ("file", Value::str(self.file.clone())),
            ("line", Value::int(self.line as i64)),
            ("kind", Value::str(self.kind.clone())),
            ("text", Value::str(self.text.clone())),
        ])
    }

    fn from_value(v: &Value) -> Option<Hit> {
        Some(Hit {
            file: v.get("file")?.as_str()?.to_string(),
            line: v.get("line").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
            kind: str_of(v, "kind"),
            text: str_of(v, "text"),
        })
    }

    /// `src/a.rs:40 \`#[ignore]\` (test_skip)`.
    pub fn shown(&self) -> String {
        let text: String = mh_core::text::flat(&self.text)
            .chars()
            .map(|c| if c == '`' { '\'' } else { c })
            .take(160)
            .collect();
        format!(
            "{}:{} `{}` ({})",
            self.file,
            self.line,
            text.trim(),
            self.kind
        )
    }
}

fn str_of(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// One diff: a worktree and two commits (full ids).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diff {
    pub worktree: PathBuf,
    pub base: String,
    pub head: String,
}

impl Diff {
    /// `C:/lane d14ced2d0a..e9ebf98b11`.
    pub fn label(&self) -> String {
        format!(
            "{} {}..{}",
            show_path(&self.worktree),
            short(&self.base),
            short(&self.head)
        )
    }
}

/// The verdict for one diff.
#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub diff: Diff,
    pub tool: String,
    pub at: u64,
    pub hits: Vec<Hit>,
    pub more: u64,
    pub with_reason: u64,
    pub not_added: u64,
}

impl Verdict {
    pub fn red(&self) -> bool {
        !self.hits.is_empty()
    }

    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            ("worktree", Value::str(show_path(&self.diff.worktree))),
            ("base", Value::str(self.diff.base.clone())),
            ("head", Value::str(self.diff.head.clone())),
            ("red", Value::Bool(self.red())),
            ("tool", Value::str(self.tool.clone())),
            ("at", Value::int(self.at as i64)),
            (
                "hits",
                Value::Array(self.hits.iter().map(Hit::to_value).collect()),
            ),
            ("more", Value::int(self.more as i64)),
            ("with_reason", Value::int(self.with_reason as i64)),
            ("not_added", Value::int(self.not_added as i64)),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Verdict> {
        let num = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
        let diff = diff_from(v)?;
        Some(Verdict {
            diff,
            tool: str_of(v, "tool"),
            at: num("at"),
            hits: v
                .get("hits")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Hit::from_value).collect())
                .unwrap_or_default(),
            more: num("more"),
            with_reason: num("with_reason"),
            not_added: num("not_added"),
        })
    }

    pub fn evidence(&self) -> String {
        let total = self.hits.len() as u64 + self.more;
        let shown: Vec<String> = self.hits.iter().take(3).map(Hit::shown).collect();
        let rest = total.saturating_sub(shown.len() as u64);
        let tail = if rest > 0 {
            format!("; +{rest} more (`mem-harness gate status` lists them)")
        } else {
            String::new()
        };
        format!(
            "{total} added suppression{} per {} at {}: {}{tail}",
            if total == 1 { "" } else { "s" },
            self.tool,
            utc(self.at),
            shown.join("; ")
        )
    }
}

fn diff_from(v: &Value) -> Option<Diff> {
    let worktree = v.get("worktree")?.as_str()?.trim();
    let base = v.get("base")?.as_str()?.trim();
    let head = v.get("head")?.as_str()?.trim();
    (!worktree.is_empty() && is_sha(base) && is_sha(head)).then(|| Diff {
        worktree: PathBuf::from(worktree),
        base: base.to_string(),
        head: head.to_string(),
    })
}

/// A person's waiver of one diff.
#[derive(Clone, Debug, PartialEq)]
pub struct Waiver {
    pub diff: Diff,
    pub reason: String,
    pub at: u64,
    pub by: String,
}

impl Waiver {
    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            ("worktree", Value::str(show_path(&self.diff.worktree))),
            ("base", Value::str(self.diff.base.clone())),
            ("head", Value::str(self.diff.head.clone())),
            ("reason", Value::str(self.reason.clone())),
            ("at", Value::int(self.at as i64)),
            ("by", Value::str(self.by.clone())),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Waiver> {
        Some(Waiver {
            diff: diff_from(v)?,
            reason: str_of(v, "reason"),
            at: v.get("at").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
            by: str_of(v, "by"),
        })
    }

    pub fn line(&self) -> String {
        let by = if self.by.is_empty() {
            "a person".to_string()
        } else {
            self.by.clone()
        };
        format!(
            "{} waived by {by} at {}: {}",
            self.diff.label(),
            utc(self.at),
            mh_core::text::shown(
                &mh_core::text::flat(&self.reason),
                200,
                "mem-harness gate status"
            )
        )
    }
}

/// `2026-12-17T09:31:00Z`.
pub fn utc(at: u64) -> String {
    mh_core::inbox::utc(UNIX_EPOCH + Duration::from_secs(at))
}

/// What the gate reaches outside itself.
pub struct Ctx<'a> {
    pub project: &'a Path,
    pub harness: Option<&'a Path>,
    pub run: &'a Runner<'a>,
    pub now: u64,
}

impl Ctx<'_> {
    pub fn store_of(&self, worktree: &Path) -> Option<PathBuf> {
        store_dir(self.harness, self.project, &main_root(worktree))
    }

    pub fn stores(&self) -> Vec<PathBuf> {
        if let Some(h) = self.harness {
            drop_legacy_gate_file(h);
        }
        let home =
            top_of(self.project).map_or_else(|| self.project.to_path_buf(), |t| main_root(&t));
        let mut out: Vec<PathBuf> = store_dir(self.harness, self.project, &home)
            .into_iter()
            .collect();
        if let Some(h) = self.harness {
            let text = std::fs::read_to_string(h.join(store::REPOS)).unwrap_or_default();
            for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                if let Some(d) = store_dir(self.harness, self.project, Path::new(line)) {
                    if !out.contains(&d) {
                        out.push(d);
                    }
                }
            }
        }
        out
    }

    fn note_repo(&self, main: &Path) {
        let Some(h) = self.harness else { return };
        let home =
            top_of(self.project).map_or_else(|| self.project.to_path_buf(), |t| main_root(&t));
        if same_path(&home, main) {
            return;
        }
        let line = show_path(main);
        let file = h.join(store::REPOS);
        let known = std::fs::read_to_string(&file).unwrap_or_default();
        if known.lines().any(|l| l.trim() == line) {
            return;
        }
        let _ = std::fs::create_dir_all(h);
        append_line(&file, &line);
    }
}

fn record_for(ctx: &Ctx, diff: &Diff, rep: &Reported) -> Option<Verdict> {
    let store = ctx.store_of(&diff.worktree)?;
    let added = added_lines(
        ctx.run,
        &diff.worktree,
        &diff.base,
        &diff.head,
        &files_of(rep),
    )?;
    let (mut hits, dropped, reasoned) = confirm(&added, rep);
    let more = hits.len().saturating_sub(MAX_HITS) as u64;
    hits.truncate(MAX_HITS);
    let v = Verdict {
        diff: diff.clone(),
        tool: TOOL.to_string(),
        at: ctx.now,
        hits,
        more,
        with_reason: rep.with_reason + reasoned,
        not_added: dropped,
    };
    let before = std::fs::read_to_string(verdict_file(&store, diff))
        .ok()
        .and_then(|t| mh_json::parse(t.trim()).ok())
        .and_then(|j| Verdict::from_value(&j));
    // Never allow a spoofed/empty PostToolUse `chisel_diff_impact` response to downgrade
    // a standing RED verdict while its confirmed suppression hits remain in `git diff`.
    if let Some(ref prior) = before {
        if prior.red() && !v.red() {
            if diff.base != diff.head {
                // Committed diff `base..head` is immutable; confirmed suppressions cannot vanish.
                return Some(prior.clone());
            }
            let prior_files: Vec<String> = prior
                .hits
                .iter()
                .map(|h| h.file.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            let prior_rep = Reported {
                red: prior.hits.clone(),
                ..Reported::default()
            };
            let still_present = match added_lines(
                ctx.run,
                &diff.worktree,
                &diff.base,
                &diff.head,
                &prior_files,
            ) {
                Some(added) => !confirm(&added, &prior_rep).0.is_empty(),
                None => true,
            };
            if still_present {
                return Some(prior.clone());
            }
        }
    }
    if !save_verdict(&store, &v) {
        return None;
    }
    ctx.note_repo(&main_root(&diff.worktree));
    let was_same = before.is_some_and(|b| b.hits == v.hits);
    if v.red() && !was_same && waiver_for_diff(&store, diff).is_none() {
        append_line(&store.join(store::NEWS), &red_line(&v));
    }
    Some(v)
}

fn arg<'a>(args: Option<&'a Value>, key: &str) -> Option<&'a str> {
    args?
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Read one `chisel_diff_impact` answer and keep the verdict for the diff it
/// read. Recognizes Chisel's finalized top-level fields (`checkout`, `head`,
/// `base_ref`) as well as `worktree`, `head_commit`, `base_commit`, `base`.
pub fn record_answer(ctx: &Ctx, args: Option<&Value>, payload: &Value) -> Option<Verdict> {
    if let Some(h) = ctx.harness {
        drop_legacy_gate_file(h);
    }
    let rep = reported(payload)?;
    if from_old_map(payload) {
        return None;
    }
    let named = field(payload, "checkout")
        .or_else(|| field(payload, "worktree"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| arg(args, "worktree_root"))
        .or_else(|| arg(args, "project_dir"));
    let worktree = top_of(named.map_or(ctx.project, Path::new))?;
    let head = field(payload, "head")
        .or_else(|| field(payload, "head_commit"))
        .and_then(Value::as_str)
        .filter(|s| is_sha(s))
        .map(str::to_string)
        .or_else(|| head_of(ctx.run, &worktree))?;
    let sha_field = field(payload, "base_commit")
        .or_else(|| field(payload, "base_ref"))
        .and_then(Value::as_str)
        .filter(|s| is_sha(s))
        .map(str::to_string);
    let base = match sha_field {
        Some(b) => b,
        None => {
            let said = field(payload, "base_ref")
                .or_else(|| field(payload, "base"))
                .and_then(Value::as_str)
                .map(str::trim);
            match (
                said.filter(|s| !s.is_empty()),
                arg(args, "ref"),
                arg(args, "since"),
            ) {
                (Some(b), _, _) => resolve(ctx.run, &worktree, b)?,
                (None, Some(r), _) => resolve(ctx.run, &worktree, r)?,
                (None, None, Some(s)) => merge_base(ctx.run, &worktree, s, "HEAD")?,
                (None, None, None) => head.clone(),
            }
        }
    };
    let diff = Diff {
        worktree,
        base,
        head,
    };
    let v = record_for(ctx, &diff, &rep);
    if let Some(store) = ctx.store_of(&diff.worktree) {
        prune(ctx, &store);
    }
    v
}

/// What the gate says about the diff a reviewer is started on.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    NoDiff,
    NoVerdict(Diff),
    Green(Diff),
    Waived(Waiver),
    Red(Verdict),
}

fn compute(ctx: &Ctx, cfg: &Config, diff: &Diff) -> Option<Verdict> {
    let chisel = cfg.backend("chisel")?;
    let program = chisel
        .ready
        .as_ref()
        .and_then(|r| r.command.first().cloned())
        .unwrap_or_else(|| chisel.command.clone());
    let project_top = top_of(ctx.project)?;
    if !same_path(&main_root(&project_top), &main_root(&diff.worktree))
        || head_of(ctx.run, &diff.worktree).as_deref() != Some(diff.head.as_str())
    {
        return None;
    }
    let tree = show_path(&diff.worktree);
    let mut args = vec![
        "diff-impact",
        "--ref",
        diff.base.as_str(),
        "--no-auto-update",
        "--json",
    ];
    if !same_path(&project_top, &diff.worktree) {
        args.extend(["--worktree", tree.as_str()]);
    }
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
    let out = (ctx.run)(&program, &args, ctx.project, timeout).ok()?;
    if out.code != Some(0) {
        return None;
    }
    let payload = mh_json::parse(out.stdout.trim()).ok()?;
    let rep = reported(&payload)?;
    if from_old_map(&payload) {
        return None;
    }
    record_for(ctx, diff, &rep)
}

/// The verdict for the diff a reviewer's prompt names, looked up, or computed
/// from Chisel's answer for that worktree when none is kept.
pub fn for_reviewer(ctx: &Ctx, cfg: &Config, text: &str, cwd: Option<&Path>) -> Outcome {
    if let Some(h) = ctx.harness {
        drop_legacy_gate_file(h);
    }
    let Some(diff) = named_diff(ctx, text, cwd) else {
        return Outcome::NoDiff;
    };
    let Some(store) = ctx.store_of(&diff.worktree) else {
        return Outcome::NoVerdict(diff);
    };
    ctx.note_repo(&main_root(&diff.worktree));
    if let Some(w) = waiver_for_diff(&store, &diff) {
        return Outcome::Waived(w);
    }
    let mut heads = BTreeMap::new();
    let kept: Vec<Verdict> = verdicts(&store)
        .into_iter()
        .filter(|v| {
            same_path(&v.diff.worktree, &diff.worktree)
                && v.diff.head == diff.head
                && stands(ctx.run, &v.diff, &mut heads)
        })
        .collect();
    let verdict = kept
        .iter()
        .find(|v| v.diff.base == diff.base)
        .cloned()
        .or_else(|| {
            let wider = kept
                .iter()
                .find(|v| is_ancestor(ctx.run, &diff.worktree, &v.diff.base, &diff.base))?;
            if wider.more > 0 {
                return None;
            }
            let rep = Reported {
                red: wider.hits.clone(),
                with_reason: wider.with_reason,
                ..Reported::default()
            };
            let mut narrowed = record_for(
                &Ctx {
                    now: wider.at,
                    ..*ctx
                },
                &diff,
                &rep,
            )?;
            narrowed.not_added = 0;
            Some(narrowed)
        })
        .or_else(|| compute(ctx, cfg, &diff));
    match verdict {
        None => Outcome::NoVerdict(diff),
        Some(v) if v.red() => Outcome::Red(v),
        Some(_) => Outcome::Green(diff),
    }
}

/// Fallback check for an explicit critic/reviewer dispatch whose prompt omits a
/// literal `base..head` range: returns any standing unwaived RED verdict recorded
/// against the repository's current `HEAD`.
pub fn standing_red_for_head(ctx: &Ctx, cwd: Option<&Path>) -> Option<Verdict> {
    let start = cwd.unwrap_or(ctx.project);
    let worktree = top_of(start).or_else(|| top_of(ctx.project))?;
    let head = head_of(ctx.run, &worktree)?;
    let store = ctx.store_of(&worktree)?;
    let mut heads = BTreeMap::new();
    verdicts(&store).into_iter().find(|v| {
        v.red()
            && same_path(&v.diff.worktree, &worktree)
            && v.diff.head == head
            && stands(ctx.run, &v.diff, &mut heads)
            && waiver_for_diff(&store, &v.diff).is_none()
    })
}
