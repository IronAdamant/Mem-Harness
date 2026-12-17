//! Git helpers and diff-range extraction from reviewer prompts.

use super::{Ctx, Diff};
use crate::brief::Runner;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const GIT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FILES: usize = 60;

/// A path as shown and stored: `/`-separated, so it can be pasted into any shell.
pub fn show_path(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

pub(crate) fn short(sha: &str) -> &str {
    sha.get(..10).unwrap_or(sha)
}

pub(crate) fn is_sha(s: &str) -> bool {
    s.len() >= 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn git(run: &Runner, dir: &Path, args: &[&str]) -> Option<String> {
    let mut argv = vec!["--no-optional-locks"];
    argv.extend_from_slice(args);
    let out = run("git", &argv, dir, GIT_TIMEOUT).ok()?;
    (out.code == Some(0)).then_some(out.stdout)
}

/// A revision as it may be given to git: no option, no shell or path
/// trick, only the characters a ref, an id or `~1` / `^2` needs.
pub fn plain_rev(rev: &str) -> bool {
    !rev.is_empty()
        && rev.len() <= 200
        && !rev.starts_with(['-', '.', '/'])
        && !rev.ends_with(['.', '/'])
        && !rev.contains("..")
        && rev
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./~^@-".contains(&b))
}

/// The full id of the commit `rev` names in `dir`'s repository.
pub fn resolve(run: &Runner, dir: &Path, rev: &str) -> Option<String> {
    if !plain_rev(rev) {
        return None;
    }
    let spec = format!("{rev}^{{commit}}");
    let out = git(run, dir, &["rev-parse", "--verify", "--quiet", &spec])?;
    let sha = out.trim();
    is_sha(sha).then(|| sha.to_string())
}

/// The commit a worktree is at now.
pub fn head_of(run: &Runner, worktree: &Path) -> Option<String> {
    resolve(run, worktree, "HEAD")
}

/// The top folder of the git worktree `dir` is in.
pub fn top_of(dir: &Path) -> Option<PathBuf> {
    let dir = mh_core::project::canonical(dir).ok()?;
    let dir = if dir.is_dir() {
        dir
    } else {
        dir.parent()?.to_path_buf()
    };
    mh_core::project::git_root(&dir)
}

/// The repository's main checkout for a worktree's top folder: the folder
/// itself, or for a linked worktree (`.git` is a file) the folder that
/// holds the shared `.git`. Read from git's own files; no command is run.
pub fn main_root(top: &Path) -> PathBuf {
    let linked = || -> Option<PathBuf> {
        let text = std::fs::read_to_string(top.join(".git")).ok()?;
        let gitdir = text.lines().find_map(|l| l.strip_prefix("gitdir:"))?.trim();
        let gitdir = top.join(gitdir);
        let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
        let common = mh_core::project::canonical(&gitdir.join(common.trim())).ok()?;
        if common.file_name().is_some_and(|n| n == ".git") {
            common.parent().map(Path::to_path_buf)
        } else {
            Some(common)
        }
    };
    if top.join(".git").is_file() {
        linked().unwrap_or_else(|| top.to_path_buf())
    } else {
        top.to_path_buf()
    }
}

pub(crate) fn path_key(p: &Path) -> String {
    let p = mh_core::project::canonical(p).unwrap_or_else(|_| p.to_path_buf());
    let s = show_path(&p);
    let s = s.trim_end_matches('/').to_string();
    if cfg!(any(windows, target_os = "macos")) {
        s.to_lowercase()
    } else {
        s
    }
}

/// Whether two paths name one folder (case ignored where the file system does).
pub fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

pub(crate) fn merge_base(run: &Runner, dir: &Path, a: &str, b: &str) -> Option<String> {
    if !plain_rev(a) || !plain_rev(b) {
        return None;
    }
    let out = git(run, dir, &["merge-base", a, b])?;
    let sha = out.trim();
    is_sha(sha).then(|| sha.to_string())
}

pub(crate) fn is_ancestor(run: &Runner, dir: &Path, older: &str, newer: &str) -> bool {
    older == newer
        || run(
            "git",
            &[
                "--no-optional-locks",
                "merge-base",
                "--is-ancestor",
                older,
                newer,
            ],
            dir,
            GIT_TIMEOUT,
        )
        .is_ok_and(|o| o.code == Some(0))
}

/// The lines added since `base` in `files`: per file, the 1-based line in the
/// new file and its text. When `worktree` is currently at `head`, diffs `base`
/// against the live working tree (covering both committed changes since `base`
/// and uncommitted working-tree edits even when `base == head`, plus newly
/// untracked files); otherwise diffs `base` to `head`. `None` when git fails.
pub(crate) fn added_lines(
    run: &Runner,
    worktree: &Path,
    base: &str,
    head: &str,
    files: &[String],
) -> Option<BTreeMap<String, BTreeMap<u64, String>>> {
    let mut out: BTreeMap<String, BTreeMap<u64, String>> = BTreeMap::new();
    if files.is_empty() {
        return Some(out);
    }
    let at_head = head_of(run, worktree).as_deref() == Some(head);
    if !at_head && base == head {
        return Some(out);
    }
    let mut args: Vec<&str> = vec![
        "-c",
        "core.quotepath=false",
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-U0",
        base,
    ];
    if !at_head {
        args.push(head);
    }
    args.push("--");
    args.extend(files.iter().take(MAX_FILES).map(String::as_str));
    let text = git(run, worktree, &args)?;
    let mut file: Option<String> = None;
    let mut line_no = 0u64;
    let mut in_hunk = false;
    for line in text.lines() {
        if line.starts_with("diff --git ") {
            file = None;
            in_hunk = false;
        } else if !in_hunk && line.starts_with("+++ ") {
            file = line
                .strip_prefix("+++ b/")
                .map(|p| p.trim_end_matches('\t').to_string());
        } else if let Some(rest) = line.strip_prefix("@@ ") {
            in_hunk = true;
            line_no = rest
                .split_once('+')
                .map(|(_, t)| {
                    t.chars()
                        .take_while(char::is_ascii_digit)
                        .collect::<String>()
                })
                .and_then(|d| d.parse().ok())
                .unwrap_or(0);
        } else if in_hunk {
            if let (Some(text), Some(f)) = (line.strip_prefix('+'), file.as_ref()) {
                out.entry(f.clone())
                    .or_default()
                    .insert(line_no, text.to_string());
                line_no += 1;
            } else if line.starts_with(' ') {
                line_no += 1;
            }
        }
    }
    if at_head {
        let mut st_args: Vec<&str> = vec![
            "-c",
            "core.quotepath=false",
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
        ];
        st_args.extend(files.iter().take(MAX_FILES).map(String::as_str));
        if let Some(status) = git(run, worktree, &st_args) {
            for line in status.lines() {
                if let Some(rel) = line.strip_prefix("?? ").map(str::trim) {
                    let norm = rel.replace('\\', "/");
                    if out.contains_key(&norm) {
                        continue;
                    }
                    if let Ok(raw) = std::fs::read_to_string(worktree.join(rel)) {
                        let entry = out.entry(norm).or_default();
                        for (idx, text) in raw.lines().enumerate() {
                            entry.insert(idx as u64 + 1, text.to_string());
                        }
                    }
                }
            }
        }
    }
    Some(out)
}

/// `a..b` and `a...b` pairs in a text, in order: (left, right, three dots).
pub(crate) fn ranges_in(text: &str) -> Vec<(String, String, bool)> {
    let mut out: Vec<(String, String, bool)> = Vec::new();
    let split = |c: char| c.is_whitespace() || "`'\"()[]{}<>,;".contains(c);
    for token in text.split(split) {
        let token = token.trim_end_matches(['.', ':', '!', '?']);
        let Some((left, rest)) = token.split_once("..") else {
            continue;
        };
        let three = rest.starts_with('.');
        let right = rest.strip_prefix('.').unwrap_or(rest);
        if !plain_rev(left) || !plain_rev(right) {
            continue;
        }
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        if digits(left) && digits(right) && left.len() < 7 && right.len() < 7 {
            continue;
        }
        let pair = (left.to_string(), right.to_string(), three);
        if !out.contains(&pair) {
            out.push(pair);
        }
        if out.len() == 6 {
            break;
        }
    }
    out
}

/// Folders and files a text names by absolute path that exist, in order.
pub(crate) fn paths_in(text: &str) -> Vec<PathBuf> {
    let bytes = text.as_bytes();
    let starts_path = |i: usize| -> bool {
        let prev_ok =
            i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || b"\\/._-~".contains(&bytes[i - 1]));
        if !prev_ok {
            return false;
        }
        let drive = bytes[i].is_ascii_alphabetic()
            && bytes.get(i + 1) == Some(&b':')
            && matches!(bytes.get(i + 2), Some(b'\\' | b'/'));
        let rooted = bytes[i] == b'/'
            && bytes
                .get(i + 1)
                .is_some_and(|b| b.is_ascii_alphanumeric() || b"._~".contains(b));
        let home = bytes[i] == b'~' && matches!(bytes.get(i + 1), Some(b'/' | b'\\'));
        drive || (rooted && !cfg!(windows)) || home
    };
    let mut out: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    let mut starts = 0;
    while i < bytes.len() && starts < 16 && out.len() < 6 {
        if !text.is_char_boundary(i) || !starts_path(i) {
            i += 1;
            continue;
        }
        starts += 1;
        let run_len = text[i..]
            .find(|c: char| "`\"'<>|*?\n\r\t".contains(c))
            .unwrap_or(text.len() - i);
        let run = &text[i..i + run_len];
        let mut ends: Vec<usize> = run.match_indices(' ').map(|(n, _)| n).take(12).collect();
        ends.push(run.len());
        let mut best: Option<(usize, PathBuf)> = None;
        for end in ends {
            let cand = run[..end].trim_end_matches([',', '.', ';', ':', ')', ']', ' ']);
            if cand.len() < 3 {
                continue;
            }
            let path = match cand.strip_prefix('~') {
                Some(rest) => match mh_core::project::home() {
                    Some(h) => h.join(rest.trim_start_matches(['/', '\\'])),
                    None => continue,
                },
                None => PathBuf::from(cand),
            };
            if path.exists() {
                best = Some((end, path));
            }
        }
        match best {
            Some((end, path)) => {
                if !out.contains(&path) {
                    out.push(path);
                }
                i += end.max(1);
            }
            None => i += 1,
        }
    }
    out
}

/// The diff a reviewer's prompt names: a range `base..head` (or
/// `base...head`) whose two ends are commits of a repository the prompt
/// names by path (else the one in `cwd`, else the project's).
pub fn named_diff(ctx: &Ctx, text: &str, cwd: Option<&Path>) -> Option<Diff> {
    let ranges = ranges_in(text);
    if ranges.is_empty() {
        return None;
    }
    let mut trees: Vec<PathBuf> = Vec::new();
    let named = paths_in(text);
    for p in named
        .iter()
        .map(PathBuf::as_path)
        .chain(cwd)
        .chain(std::iter::once(ctx.project))
    {
        if let Some(top) = top_of(p) {
            if !trees.iter().any(|t| same_path(t, &top)) {
                trees.push(top);
            }
        }
        if trees.len() == 4 {
            break;
        }
    }
    for tree in &trees {
        for (left, right, three) in &ranges {
            let (Some(a), Some(head)) =
                (resolve(ctx.run, tree, left), resolve(ctx.run, tree, right))
            else {
                continue;
            };
            let base = if *three {
                match merge_base(ctx.run, tree, &a, &head) {
                    Some(b) => b,
                    None => continue,
                }
            } else {
                a
            };
            let same_repo = main_root(tree);
            let at_head = trees
                .iter()
                .filter(|t| same_path(&main_root(t), &same_repo))
                .find(|t| head_of(ctx.run, t).as_deref() == Some(head.as_str()));
            return Some(Diff {
                worktree: at_head.unwrap_or(tree).clone(),
                base,
                head,
            });
        }
    }
    None
}
