//! Quote-aware shell command guards (`gate waive`, sub-agent `measure`,
//! `~/.config/sigillum/`, `_harness/gate/`, and `brief.protected`).

#[path = "shell_lex.rs"]
mod lex;
#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;

pub use lex::strip_shell_escapes;

use super::{is_sigillum_config_path, matched_pattern, norm_abs};
use lex::{cmd_stem, command_index, expand_segments, Segment, Tok};
use mh_core::Config;
use std::path::{Path, PathBuf};

/// Detect a shell command invoking `mem-harness gate waive` (person-only in a
/// terminal), without false-positiving on search/commit arguments like
/// `rg "gate waive"` or `git commit -m "harden gate waive guard"`.
pub fn is_shell_gate_waive(cmd: &str) -> bool {
    for seg in expand_segments(cmd, 0) {
        let Some(ci) = command_index(&seg) else {
            continue;
        };
        let stem = cmd_stem(&seg.tokens[ci].text);
        let rest: Vec<String> = seg.tokens[ci + 1..]
            .iter()
            .map(|t| t.text.to_ascii_lowercase())
            .collect();
        if stem == "mem-harness"
            && rest.first().map(String::as_str) == Some("gate")
            && rest.get(1).map(String::as_str) == Some("waive")
        {
            return true;
        }
        if stem == "cargo" {
            if let Some(dd) = rest.iter().position(|t| t == "--") {
                if rest.get(dd + 1).map(String::as_str) == Some("gate")
                    && rest.get(dd + 2).map(String::as_str) == Some("waive")
                {
                    return true;
                }
            }
        }
    }
    false
}

fn segment_is_measure(seg: &Segment) -> bool {
    let Some(ci) = command_index(seg) else {
        return false;
    };
    let stem = cmd_stem(&seg.tokens[ci].text);
    stem == "mem-harness"
        && seg
            .tokens
            .get(ci + 1)
            .is_some_and(|t| t.text.eq_ignore_ascii_case("measure"))
}

fn segment_is_write(seg: &Segment) -> bool {
    if seg.has_file_redir {
        return true;
    }
    let Some(ci) = command_index(seg) else {
        return false;
    };
    let raw_low = seg.tokens[ci].text.to_ascii_lowercase();
    if [
        "::writealltext",
        "::writeallbytes",
        "::writealllines",
        "::appendalltext",
        "::appendalllines",
        "::delete",
        "::replace",
        "::move",
        "::copy",
        "::create",
    ]
    .iter()
    .any(|m| raw_low.contains(m))
    {
        return true;
    }
    let stem = cmd_stem(&seg.tokens[ci].text);
    const WRITE_CMDS: &[&str] = &[
        "tee",
        "cp",
        "copy",
        "cpi",
        "copy-item",
        "mv",
        "move",
        "mi",
        "move-item",
        "ren",
        "rename",
        "rni",
        "rename-item",
        "rm",
        "del",
        "erase",
        "ri",
        "remove-item",
        "clc",
        "clear-content",
        "sc",
        "set-content",
        "ac",
        "add-content",
        "out-file",
        "ni",
        "new-item",
        "si",
        "set-item",
        "chmod",
        "chown",
        "icacls",
        "takeown",
        "attrib",
        "robocopy",
        "xcopy",
        "ln",
        "mklink",
        "fsutil",
        "truncate",
        "dd",
        "install",
        "touch",
    ];
    if WRITE_CMDS.contains(&stem.as_str()) {
        return true;
    }
    if matches!(stem.as_str(), "sed" | "perl") {
        return seg.tokens[ci + 1..]
            .iter()
            .any(|t| t.text == "-i" || t.text.starts_with("-i"));
    }
    if stem == "git" {
        return git_subcommand(&seg.tokens[ci + 1..]).is_some_and(|sub| {
            matches!(
                sub.as_str(),
                "checkout" | "restore" | "mv" | "rm" | "apply" | "reset" | "clean" | "stash"
            )
        });
    }
    false
}

fn git_subcommand(args: &[Tok]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let t = args[i].text.as_str();
        if matches!(t, "-C" | "-c" | "--git-dir" | "--work-tree") {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(t.to_ascii_lowercase());
    }
    None
}

fn git_effective_cwd(base: &Path, args: &[Tok]) -> PathBuf {
    let mut dir = base.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        let t = args[i].text.as_str();
        if t == "-C" {
            if let Some(next) = args.get(i + 1) {
                let p = PathBuf::from(expand_home_prefix(next.text.trim()));
                dir = if p.is_absolute() { p } else { dir.join(p) };
            }
            i += 2;
            continue;
        }
        if let Some(inline) = t.strip_prefix("-C").filter(|s| !s.is_empty()) {
            let p = PathBuf::from(expand_home_prefix(inline.trim()));
            dir = if p.is_absolute() { p } else { dir.join(p) };
            i += 1;
            continue;
        }
        if matches!(t, "-c" | "--git-dir" | "--work-tree") {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    dir
}

fn robocopy_extra_paths(args: &[Tok]) -> Vec<String> {
    let pos: Vec<&str> = args
        .iter()
        .map(|t| t.text.trim())
        .filter(|t| !t.is_empty() && !t.starts_with('/') && !t.starts_with('-'))
        .collect();
    if pos.len() < 3 {
        return Vec::new();
    }
    let dst = PathBuf::from(expand_home_prefix(pos[1]));
    pos[2..]
        .iter()
        .map(|f| dst.join(f).to_string_lossy().into_owned())
        .collect()
}

enum DirChange {
    Cd(String),
    Pushd(String),
    Popd,
}

fn dir_change(seg: &Segment) -> Option<DirChange> {
    let ci = command_index(seg)?;
    let stem = cmd_stem(&seg.tokens[ci].text);
    if matches!(stem.as_str(), "popd" | "pop-location") {
        return Some(DirChange::Popd);
    }
    let is_push = matches!(stem.as_str(), "pushd" | "push-location");
    if !is_push && !matches!(stem.as_str(), "cd" | "chdir" | "set-location" | "sl") {
        return None;
    }
    for tok in &seg.tokens[ci + 1..] {
        let t = tok.text.trim();
        if t.is_empty()
            || t.eq_ignore_ascii_case("/d")
            || t.eq_ignore_ascii_case("-path")
            || t.eq_ignore_ascii_case("-literalpath")
            || t.starts_with('-')
        {
            continue;
        }
        return Some(if is_push {
            DirChange::Pushd(t.to_string())
        } else {
            DirChange::Cd(t.to_string())
        });
    }
    None
}

fn expand_home_prefix(raw: &str) -> String {
    let home = mh_sys::os_home_dir().or_else(mh_core::project::home);
    let Some(h) = home else {
        return raw.to_string();
    };
    let h_str = h.to_string_lossy();
    let low = raw.to_ascii_lowercase();
    for prefix in [
        "~/",
        "~\\",
        "$home/",
        "$home\\",
        "$env:userprofile/",
        "$env:userprofile\\",
        "%userprofile%\\",
        "%userprofile%/",
    ] {
        if low.starts_with(prefix) {
            return format!("{h_str}/{}", &raw[prefix.len()..]);
        }
    }
    raw.to_string()
}

fn token_path_value(tok: &Tok) -> Option<String> {
    let raw = tok.text.trim();
    if raw.is_empty() {
        return None;
    }
    if tok.after_redir {
        return Some(expand_home_prefix(raw));
    }
    if let Some((_, rhs)) = raw.split_once('=') {
        let v = rhs.trim();
        return (!v.is_empty()).then(|| expand_home_prefix(v));
    }
    if raw.starts_with('-') {
        if let Some((_, rhs)) = raw.split_once(':') {
            let v = rhs.trim();
            return (!v.is_empty()).then(|| expand_home_prefix(v));
        }
        return None;
    }
    Some(expand_home_prefix(raw))
}

/// Check a shell command for prohibited operations:
/// 1. Invoking `mem-harness gate waive` (person-only in a terminal).
/// 2. A sub-agent invoking `mem-harness measure` (lead-only).
/// 3. Writing to `<home>/.config/sigillum/` (the user's signers file).
/// 4. Writing to `_harness/gate/` (verdicts or waivers).
/// 5. Writing to any path matching `brief.protected` (session or target repo).
pub fn shell_command_denial_for(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    cmd: &str,
    harness: Option<&Path>,
    is_subagent: bool,
) -> Option<String> {
    if is_shell_gate_waive(cmd) {
        return Some(
            "mem-harness gate waive is person-only and cannot be run by an agent; ask the user to run it in a terminal.".into(),
        );
    }
    let segs = expand_segments(cmd, 0);
    if is_subagent && segs.iter().any(segment_is_measure) {
        return Some(
            "mem-harness measure is for the lead only and does not show a sub-agent figures about itself.".into(),
        );
    }
    let mut effective_cwd: PathBuf = if cwd.as_os_str().is_empty() {
        project.to_path_buf()
    } else {
        cwd.to_path_buf()
    };
    let mut dir_stack: Vec<PathBuf> = Vec::new();
    let gate_dir = harness.map(|h| norm_abs(&h.join(crate::verdict::DIR)));

    for seg in &segs {
        if let Some(dc) = dir_change(seg) {
            match dc {
                DirChange::Cd(dir) => {
                    let p = PathBuf::from(expand_home_prefix(&dir));
                    effective_cwd = if p.is_absolute() {
                        p
                    } else {
                        effective_cwd.join(p)
                    };
                }
                DirChange::Pushd(dir) => {
                    dir_stack.push(effective_cwd.clone());
                    let p = PathBuf::from(expand_home_prefix(&dir));
                    effective_cwd = if p.is_absolute() {
                        p
                    } else {
                        effective_cwd.join(p)
                    };
                }
                DirChange::Popd => {
                    if let Some(prev) = dir_stack.pop() {
                        effective_cwd = prev;
                    }
                }
            }
            continue;
        }
        if !segment_is_write(seg) {
            continue;
        }
        let seg_low = seg
            .tokens
            .iter()
            .map(|t| t.text.to_ascii_lowercase().replace('\\', "/"))
            .collect::<Vec<_>>()
            .join(" ");
        if seg_low.contains(".config/sigillum") || seg_low.contains("allowed_signers") {
            return Some(
                "writes under ~/.config/sigillum/ (the user's signers file) are blocked by built-in protection; only the user may edit allowed_signers.".into(),
            );
        }
        if seg_low.contains("_harness/gate/")
            || seg_low.ends_with("_harness/gate")
            || seg_low.contains("gate/waivers")
            || seg_low.contains("gate/verdicts")
            || gate_dir
                .as_deref()
                .is_some_and(|g| !g.is_empty() && seg_low.contains(g))
        {
            return Some(
                "writes to mem-harness gate records/waivers are blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
            );
        }
        let ci = command_index(seg).unwrap_or(0);
        let stem = seg
            .tokens
            .get(ci)
            .map(|t| cmd_stem(&t.text))
            .unwrap_or_default();
        let seg_cwd = if stem == "git" {
            git_effective_cwd(&effective_cwd, &seg.tokens[ci + 1..])
        } else {
            effective_cwd.clone()
        };
        let mut cands: Vec<String> = Vec::new();
        for (idx, tok) in seg.tokens.iter().enumerate() {
            if idx <= ci && !tok.after_redir {
                continue;
            }
            if let Some(cand) = token_path_value(tok) {
                cands.push(cand);
            }
        }
        if stem == "robocopy" {
            cands.extend(robocopy_extra_paths(&seg.tokens[ci + 1..]));
        }
        for cand in cands {
            let (root, file) = mh_core::project::file_root(Path::new(&cand), &seg_cwd, project);
            if is_sigillum_config_path(&file) {
                return Some(
                    "writes under ~/.config/sigillum/ (the user's signers file) are blocked by built-in protection; only the user may edit allowed_signers.".into(),
                );
            }
            if crate::verdict::is_record_path(&file, harness) {
                return Some(
                    "writes to mem-harness gate records/waivers are blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
                );
            }
            if let Some((pat, rel)) =
                matched_pattern(cfg, &root, &file).or_else(|| matched_pattern(cfg, project, &file))
            {
                return Some(format!(
                    "shell write to `{rel}` is blocked by brief.protected (`{pat}`); take changes to protected files to the owner."
                ));
            }
            if root != project {
                if let Ok(repo_cfg) = Config::load(&root) {
                    if let Some((pat, rel)) = matched_pattern(&repo_cfg, &root, &file) {
                        return Some(format!(
                            "shell write to `{rel}` is blocked by brief.protected (`{pat}`); take changes to protected files to the owner."
                        ));
                    }
                }
            }
        }
    }
    None
}

/// Convenience wrapper for [`shell_command_denial_for`] with default config.
pub fn shell_command_denial(cmd: &str, harness: Option<&Path>) -> Option<String> {
    shell_command_denial_for(
        &Config::builtin(),
        Path::new("."),
        Path::new("."),
        cmd,
        harness,
        false,
    )
}
