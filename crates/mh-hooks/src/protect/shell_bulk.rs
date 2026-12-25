//! Bulk/archive/patch, in-place editor, `find -delete`, and destructive `git`
//! mutation classifiers for shell command guards (MH2-2).

use super::shell_expand::find_search_roots;
use super::shell_guards::{git_checkout_is_force, git_reset_is_destructive};
use super::shell_lex::{expand_home_prefix, unescape_subcmd_token, Tok};

/// Detect in-place file modification flags on `sed`, `awk`/`gawk`, `perl`, and `ruby`.
pub(super) fn is_inplace_editor_write(stem: &str, args: &[Tok]) -> bool {
    match stem {
        "sed" => args.iter().take_while(|t| t.text != "--").any(|t| {
            let low = t.text.to_ascii_lowercase();
            low == "-i"
                || low.starts_with("-i")
                || low == "--in-place"
                || low.starts_with("--in-place=")
        }),
        "perl" | "ruby" => args.iter().take_while(|t| t.text != "--").any(|t| {
            let s = t.text.as_str();
            if s == "-i" || s.starts_with("-i") {
                return true;
            }
            // Bundled short flags like `-pi`, `-ni`, `-pie`, `-pi.bak`.
            if s.starts_with('-') && !s.starts_with("--") && s.len() >= 2 {
                if let Some(i_pos) = s[1..].find('i') {
                    return s[1..1 + i_pos]
                        .bytes()
                        .all(|b| matches!(b, b'p' | b'n' | b'l' | b'w' | b'a' | b'0' | b's'));
                }
            }
            false
        }),
        "awk" | "gawk" | "mawk" | "nawk" => {
            for (idx, tok) in args.iter().enumerate() {
                let low = tok.text.to_ascii_lowercase();
                if low == "--" {
                    break;
                }
                if matches!(low.as_str(), "-i" | "--include")
                    && args
                        .get(idx + 1)
                        .is_some_and(|n| n.text.to_ascii_lowercase().starts_with("inplace"))
                {
                    return true;
                }
                if low == "-iinplace" || low == "-i=inplace" || low.starts_with("--include=inplace")
                {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

fn tar_is_extract(args: &[Tok]) -> bool {
    for tok in args {
        let s = tok.text.as_str();
        if s == "--" {
            break;
        }
        let low = s.to_ascii_lowercase();
        if low == "--extract" || low == "--get" {
            return true;
        }
        if s.starts_with('-') && !s.starts_with("--") && s[1..].contains('x') {
            return true;
        }
    }
    // Traditional bundled tar mode without leading dash (`tar xf evil.tar`).
    args.first().is_some_and(|t| {
        let s = t.text.as_str();
        !s.starts_with('-')
            && s.len() <= 8
            && s.contains('x')
            && s.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

fn unzip_is_readonly(args: &[Tok]) -> bool {
    args.iter().take_while(|t| t.text != "--").any(|t| {
        matches!(
            t.text.as_str(),
            "-l" | "-Z" | "-t" | "-v" | "-p" | "-c" | "--list"
        )
    })
}

fn sevenzip_is_extract(args: &[Tok]) -> bool {
    args.first()
        .is_some_and(|t| matches!(t.text.to_ascii_lowercase().as_str(), "x" | "e"))
}

fn patch_is_dry_run(args: &[Tok]) -> bool {
    args.iter()
        .take_while(|t| t.text != "--")
        .any(|t| t.text == "--dry-run")
}

/// Detect archive extraction or patch commands that overwrite files on disk.
pub(super) fn is_archive_or_patch_write(stem: &str, args: &[Tok]) -> bool {
    match stem {
        "tar" => tar_is_extract(args),
        "unzip" => !unzip_is_readonly(args),
        "expand-archive" => true,
        "7z" | "7za" | "7zz" | "7zr" => sevenzip_is_extract(args),
        "patch" => !patch_is_dry_run(args),
        _ => false,
    }
}

/// Extract target directories/files for archive/patch commands (always checked as
/// directory mutations so locked/protected paths under the target dir or `.` block).
pub(super) fn archive_or_patch_targets(stem: &str, args: &[Tok]) -> Vec<String> {
    let mut out = Vec::new();
    match stem {
        "tar" => {
            let mut dir: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                let t = args[i].text.trim();
                if matches!(t, "-C" | "--directory") {
                    if let Some(next) = args.get(i + 1) {
                        dir = Some(expand_home_prefix(next.text.trim()));
                    }
                    i += 2;
                    continue;
                }
                if let Some(v) = t
                    .strip_prefix("--directory=")
                    .or_else(|| t.strip_prefix("-C").filter(|s| !s.is_empty()))
                {
                    dir = Some(expand_home_prefix(v.trim()));
                }
                i += 1;
            }
            out.push(dir.unwrap_or_else(|| ".".to_string()));
        }
        "unzip" => {
            let mut dir: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                let t = args[i].text.trim();
                if t == "-d" {
                    if let Some(next) = args.get(i + 1) {
                        dir = Some(expand_home_prefix(next.text.trim()));
                    }
                    i += 2;
                    continue;
                }
                if let Some(v) = t.strip_prefix("-d").filter(|s| !s.is_empty()) {
                    dir = Some(expand_home_prefix(v.trim()));
                }
                i += 1;
            }
            out.push(dir.unwrap_or_else(|| ".".to_string()));
        }
        "expand-archive" => {
            let mut dst: Option<String> = None;
            let mut pos = Vec::new();
            let mut i = 0;
            while i < args.len() {
                let t = args[i].text.trim();
                let low = t.to_ascii_lowercase();
                if matches!(low.as_str(), "-destinationpath" | "-d") {
                    if let Some(next) = args.get(i + 1) {
                        dst = Some(expand_home_prefix(next.text.trim()));
                    }
                    i += 2;
                    continue;
                }
                if matches!(low.as_str(), "-path" | "-literalpath") {
                    i += 2;
                    continue;
                }
                if t.starts_with('-') {
                    if let Some((_, val)) = t.split_once(':') {
                        if low.starts_with("-destinationpath:") {
                            dst = Some(expand_home_prefix(val.trim()));
                        }
                    }
                    i += 1;
                    continue;
                }
                pos.push(expand_home_prefix(t));
                i += 1;
            }
            if let Some(d) = dst {
                out.push(d);
            } else if let Some(second) = pos.get(1) {
                out.push(second.clone());
            } else {
                out.push(".".to_string());
            }
        }
        "7z" | "7za" | "7zz" | "7zr" => {
            let mut dir: Option<String> = None;
            for tok in args {
                let t = tok.text.trim();
                if let Some(v) = t
                    .strip_prefix("-o")
                    .or_else(|| t.strip_prefix("-O"))
                    .filter(|s| !s.is_empty())
                {
                    dir = Some(expand_home_prefix(v.trim()));
                }
            }
            out.push(dir.unwrap_or_else(|| ".".to_string()));
        }
        "patch" => {
            let mut dir: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                let t = args[i].text.trim();
                if matches!(t, "-d" | "--directory") {
                    if let Some(next) = args.get(i + 1) {
                        dir = Some(expand_home_prefix(next.text.trim()));
                    }
                    i += 2;
                    continue;
                }
                if matches!(t, "-i" | "--input" | "-p" | "--strip" | "-o" | "--output") {
                    i += 2;
                    continue;
                }
                if !t.starts_with('-') && !t.is_empty() {
                    out.push(expand_home_prefix(t));
                }
                i += 1;
            }
            out.push(dir.unwrap_or_else(|| ".".to_string()));
        }
        _ => {}
    }
    out
}

/// Detect `find <roots...> -delete` and return its search root targets.
pub(super) fn find_delete_targets(args: &[Tok]) -> Option<Vec<String>> {
    if args.iter().any(|t| t.text.eq_ignore_ascii_case("-delete")) {
        Some(find_search_roots(args))
    } else {
        None
    }
}

/// Detect `git` subcommands that mutate tracked/working-tree state in bulk
/// (including plumbing mutators `checkout-index` and `read-tree --reset`/`-u`, `MR2-L-1`).
pub(super) fn git_is_write_subcommand(sub: &str, tail: &[Tok]) -> bool {
    match sub {
        "clean" => !super::shell_guards::git_clean_is_dry_run_only(tail),
        "reset" => git_reset_is_destructive(tail),
        "checkout" | "checkout-index" | "restore" | "mv" | "rm" => true,
        "read-tree" => git_read_tree_mutates_worktree(tail),
        "apply" => !git_apply_is_readonly(tail),
        "stash" => git_stash_is_mutating(tail),
        "branch" => git_branch_is_destructive(tail),
        "switch" => git_switch_is_force(tail),
        _ => false,
    }
}

fn git_read_tree_mutates_worktree(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        let s = t.text.trim();
        let low = s.to_ascii_lowercase();
        low == "--reset"
            || low == "-u"
            || (s.starts_with('-') && !s.starts_with("--") && s[1..].contains('u'))
    })
}

fn git_checkout_index_is_bulk(tail: &[Tok]) -> bool {
    let mut has_bulk_flag = false;
    let mut has_explicit_path = false;
    let mut after_dd = false;
    let mut i = 0;
    while i < tail.len() {
        let t = tail[i].text.trim();
        if !after_dd && t == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && t.starts_with('-') {
            let low = t.to_ascii_lowercase();
            if low == "-a"
                || low == "--all"
                || low == "--stdin"
                || (!t.starts_with("--") && t[1..].contains('a'))
            {
                has_bulk_flag = true;
            }
            if matches!(low.as_str(), "--prefix" | "--stage") {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if !t.is_empty() {
            has_explicit_path = true;
        }
        i += 1;
    }
    has_bulk_flag || !has_explicit_path
}

fn git_apply_is_readonly(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        matches!(
            t.text.to_ascii_lowercase().as_str(),
            "--check" | "--stat" | "--numstat" | "--summary"
        )
    })
}

fn git_stash_is_mutating(tail: &[Tok]) -> bool {
    let sub = tail
        .iter()
        .map(|t| unescape_subcmd_token(&t.text))
        .find(|t| !t.is_empty() && !t.starts_with('-'));
    matches!(
        sub.as_deref(),
        Some("pop" | "apply" | "drop" | "clear" | "branch")
    )
}

fn git_branch_is_destructive(tail: &[Tok]) -> bool {
    let mut has_del = false;
    let mut has_force = false;
    for tok in tail.iter().take_while(|t| t.text != "--") {
        let s = tok.text.as_str();
        if s == "-D" {
            return true;
        }
        if s == "-d" || s == "--delete" {
            has_del = true;
        } else if s == "-f" || s == "--force" {
            has_force = true;
        } else if s.starts_with('-') && !s.starts_with("--") {
            if s[1..].contains('D') {
                return true;
            }
            if s[1..].contains('d') {
                has_del = true;
            }
            if s[1..].contains('f') {
                has_force = true;
            }
        }
    }
    has_del && has_force
}

fn git_switch_is_force(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        let low = t.text.to_ascii_lowercase();
        low == "-f" || low == "--force" || low == "--discard-changes"
    })
}

fn git_checkout_creates_branch_from_head_only(tail: &[Tok]) -> bool {
    let mut has_new_branch = false;
    let mut extra_pos = 0usize;
    let mut i = 0;
    while i < tail.len() {
        let t = tail[i].text.trim();
        if t == "--" {
            return false;
        }
        if matches!(t, "-b" | "-B" | "--orphan") {
            has_new_branch = true;
            i += 2;
            continue;
        }
        if matches!(t, "--conflict" | "--pathspec-from-file") {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        extra_pos += 1;
        i += 1;
    }
    has_new_branch && extra_pos == 0
}

fn git_has_pathspec_from_file(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text.trim() != "--").any(|t| {
        let low = t.text.trim().to_ascii_lowercase();
        low == "--pathspec-from-file" || low.starts_with("--pathspec-from-file=")
    })
}

/// If a `git` subcommand mutates the whole working tree or deletes branches/stashes
/// in bulk, return a human-readable description for `check_bulk_protection`.
pub(super) fn git_bulk_command_label(sub: &str, tail: &[Tok]) -> Option<&'static str> {
    match sub {
        "reset" if git_reset_is_destructive(tail) => Some("git reset --hard"),
        "read-tree" if git_read_tree_mutates_worktree(tail) => Some("git read-tree --reset/-u"),
        "checkout-index" if git_checkout_index_is_bulk(tail) => Some("git checkout-index"),
        "apply" if !git_apply_is_readonly(tail) => Some("git apply"),
        "stash" if git_stash_is_mutating(tail) => Some("git stash"),
        "branch" if git_branch_is_destructive(tail) => Some("git branch -D"),
        "switch" if git_switch_is_force(tail) => Some("git switch -f"),
        "restore" if git_has_pathspec_from_file(tail) => Some("git restore --pathspec-from-file"),
        "checkout" => {
            if git_has_pathspec_from_file(tail) {
                return Some("git checkout --pathspec-from-file");
            }
            if git_checkout_is_force(tail) {
                return Some("git checkout --force");
            }
            if let Some(dd) = tail.iter().position(|t| t.text.trim() == "--") {
                let after = tail[dd + 1..].iter().any(|t| !t.text.trim().is_empty());
                if !after {
                    return Some("git checkout --");
                }
                return None;
            }
            if git_checkout_creates_branch_from_head_only(tail) {
                return None;
            }
            Some("git checkout <branch>")
        }
        _ => None,
    }
}
