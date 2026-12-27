//! Shell-guard helpers for global-flag-skipping CLI/`cargo run` target matchers,
//! bulk-destructive `git` inspection, directory tracking, and token path extraction (MR1-24).

use super::shell_expand::command_index;
pub(super) use super::shell_git::{
    git_checkout_is_force, git_clean_is_dry_run_only, git_config_is_write,
    git_dangerous_config_reason, git_effective_cwd, git_pathspec_cands, git_reset_is_destructive,
    git_subcommand_and_tail, segment_dangerous_git_env_assign,
};
use super::shell_lex::{cmd_stem, expand_home_prefix, strip_posix_backslash_escapes, Segment, Tok};
use super::{is_sigillum_config_path, matched_protection, norm_abs, spec_lock};
use mh_core::Config;
use std::path::{Path, PathBuf};

/// Common global flags that take a separate value argument before a subcommand
/// across `mem-harness`, `sigillum`, `adsertio`, and `legatus`.
pub(super) const MH_GLOBAL_VALUE_FLAGS: &[&str] = &[
    "--project",
    "--project-root",
    "--repo",
    "-p",
    "-r",
    "--config",
    "-c",
    "--host",
    "--profile",
    "--dir",
    "--workdir",
    "--cwd",
    "-C",
    "--data-dir",
    "--cache-dir",
    "--storage-dir",
    "--store",
    "--manifest",
    "--manifest-path",
    "-m",
    "-o",
    "--output",
];

/// Skip leading global flags (both `--flag val`, `--flag=val`, `--flag:val`,
/// and boolean flags) and return the slice starting at the first subcommand.
pub(super) fn skip_leading_flags<'a>(args: &'a [String], value_flags: &[&str]) -> &'a [String] {
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--" {
            return &args[i + 1..];
        }
        if tok.starts_with('-') {
            if !tok.contains('=')
                && !tok.contains(':')
                && value_flags.iter().any(|f| f.eq_ignore_ascii_case(tok))
            {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        return &args[i..];
    }
    &[]
}

/// Detect `gate waive` in `mem-harness` arguments (skipping leading global flags
/// before `gate` and any flags between `gate` and `waive`).
pub(super) fn is_mh_gate_waive_args(args_lower: &[String]) -> bool {
    let tail = skip_leading_flags(args_lower, MH_GLOBAL_VALUE_FLAGS);
    if tail.first().map(String::as_str) != Some("gate") {
        return false;
    }
    let sub_tail = skip_leading_flags(&tail[1..], MH_GLOBAL_VALUE_FLAGS);
    sub_tail.first().map(String::as_str) == Some("waive")
}

/// Detect `measure` in `mem-harness` arguments (skipping leading global flags).
pub(super) fn is_mh_measure_args(args_lower: &[String]) -> bool {
    let tail = skip_leading_flags(args_lower, MH_GLOBAL_VALUE_FLAGS);
    tail.first().map(String::as_str) == Some("measure")
}

/// Return the cargo subcommand (e.g. `"run"`), skipping `+toolchain` and global flags.
pub(super) fn cargo_subcommand(rest_lower: &[String]) -> Option<&str> {
    const VALUE_FLAGS: &[&str] = &[
        "--manifest-path",
        "--config",
        "--color",
        "-c",
        "-z",
        "--target-dir",
    ];
    let mut i = 0;
    while i < rest_lower.len() {
        let tok = rest_lower[i].as_str();
        if tok == "--" {
            return None;
        }
        if tok.starts_with('+') {
            i += 1;
            continue;
        }
        if tok.starts_with('-') {
            if !tok.contains('=') && VALUE_FLAGS.contains(&tok) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        return Some(tok);
    }
    None
}

fn manifest_crate_stem(raw_lower: &str) -> Option<&str> {
    let norm = raw_lower.trim().trim_end_matches(['/', '\\']);
    let without_toml = norm
        .strip_suffix("/cargo.toml")
        .or_else(|| norm.strip_suffix("\\cargo.toml"))
        .unwrap_or(norm);
    let last = without_toml.rsplit(['/', '\\']).next().unwrap_or("");
    (!last.is_empty() && last != "." && last != "..").then_some(last)
}

fn crate_name_matches(val: &str, target: &str) -> bool {
    val == target || val.starts_with(&format!("{target}-"))
}

fn cargo_explicit_targets(before_dd: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < before_dd.len() {
        let tok = before_dd[i].as_str();
        if matches!(tok, "-p" | "--package" | "--bin") {
            if let Some(v) = before_dd.get(i + 1) {
                out.push(v.clone());
            }
            i += 2;
            continue;
        }
        if matches!(tok, "--manifest-path" | "-c") {
            if let Some(v) = before_dd.get(i + 1).and_then(|s| manifest_crate_stem(s)) {
                out.push(v.to_string());
            }
            i += 2;
            continue;
        }
        if let Some(v) = tok
            .strip_prefix("-p=")
            .or_else(|| tok.strip_prefix("--package="))
            .or_else(|| tok.strip_prefix("--bin="))
        {
            if !v.is_empty() {
                out.push(v.to_string());
            }
            i += 1;
            continue;
        }
        if let Some(v) = tok
            .strip_prefix("--manifest-path=")
            .or_else(|| tok.strip_prefix("-c="))
        {
            if let Some(stem) = manifest_crate_stem(v) {
                out.push(stem.to_string());
            }
            i += 1;
            continue;
        }
        if let Some(attached) = tok.strip_prefix("-p").filter(|s| !s.is_empty()) {
            if !attached.starts_with('-') {
                out.push(attached.to_string());
            }
        }
        i += 1;
    }
    out
}

/// Returns `true` when `before_dd` explicitly targets `target` (via `-p`,
/// `--package`, `--bin`, `--manifest-path`, or `-C`).
pub(super) fn cargo_targets_crate(before_dd: &[String], target: &str) -> bool {
    cargo_explicit_targets(before_dd)
        .iter()
        .any(|v| crate_name_matches(v, target))
}

/// Returns `true` when `before_dd` explicitly targets a crate OTHER than `target`.
pub(super) fn cargo_targets_other_crate(before_dd: &[String], target: &str) -> bool {
    let targets = cargo_explicit_targets(before_dd);
    !targets.is_empty() && !targets.iter().any(|v| v.contains(target))
}

/// Returns `true` when `rest_lower` invokes `cargo run` or its built-in alias `cargo r` (`MR2-S-1`).
pub(super) fn is_cargo_run_cmd(rest_lower: &[String]) -> bool {
    matches!(cargo_subcommand(rest_lower), Some("run" | "r"))
}

/// Detect `cargo run`/`cargo r` ... `-- [--project .] gate waive` targeting `mem-harness`.
pub(super) fn is_cargo_run_gate_waive(rest_lower: &[String]) -> bool {
    if !is_cargo_run_cmd(rest_lower) {
        return false;
    }
    let Some(dd) = rest_lower.iter().position(|t| t == "--") else {
        return false;
    };
    let before = &rest_lower[..dd];
    let after = &rest_lower[dd + 1..];
    !cargo_targets_other_crate(before, "mem-harness") && is_mh_gate_waive_args(after)
}

/// Detect `cargo run`/`cargo r` ... `-- [--project .] measure` targeting `mem-harness`.
pub(super) fn is_cargo_run_measure(rest_lower: &[String]) -> bool {
    if !is_cargo_run_cmd(rest_lower) {
        return false;
    }
    let Some(dd) = rest_lower.iter().position(|t| t == "--") else {
        return false;
    };
    let before = &rest_lower[..dd];
    let after = &rest_lower[dd + 1..];
    !cargo_targets_other_crate(before, "mem-harness") && is_mh_measure_args(after)
}

pub(super) fn robocopy_extra_paths(args: &[Tok]) -> Vec<String> {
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

pub(super) enum DirChange {
    Cd(String),
    OldPwd,
    Pushd(String),
    Popd,
}

pub(super) fn dir_change(seg: &Segment) -> Option<DirChange> {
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
        if t == "-" && !is_push {
            return Some(DirChange::OldPwd);
        }
        if t.is_empty()
            || t.eq_ignore_ascii_case("/d")
            || t.eq_ignore_ascii_case("-path")
            || t.eq_ignore_ascii_case("-literalpath")
            || t.starts_with('-')
        {
            continue;
        }
        let dir_tok = if tok.unquoted_backslash {
            strip_posix_backslash_escapes(t).unwrap_or_else(|| t.to_string())
        } else {
            t.to_string()
        };
        return Some(if is_push {
            DirChange::Pushd(dir_tok)
        } else {
            DirChange::Cd(dir_tok)
        });
    }
    if !is_push {
        return Some(DirChange::Cd("~".to_string()));
    }
    None
}

pub(super) fn token_path_value(tok: &Tok) -> Option<String> {
    let raw = tok.text.trim();
    if raw.is_empty() {
        return None;
    }
    if tok.after_redir {
        return Some(expand_home_prefix(raw));
    }
    if let Some((lhs, rhs)) = raw.split_once('=') {
        let inside_var = lhs.bytes().filter(|&b| b == b'%').count() % 2 == 1
            || lhs.bytes().filter(|&b| b == b'!').count() % 2 == 1
            || (lhs.contains("${") && !lhs.contains('}'));
        if !inside_var {
            let v = rhs.trim();
            return (!v.is_empty()).then(|| expand_home_prefix(v));
        }
    }
    if raw.starts_with('-') {
        if let Some((_, rhs)) = raw.split_once(':') {
            let v = rhs.trim();
            return (!v.is_empty()).then(|| expand_home_prefix(v));
        }
        // Handle attached short output/dir flags like `curl -o.sigillum/spec-lock.manifest`,
        // `wget -Opath`, `wget -Pguard`, `curl -Kcfg`.
        if let Some(rest) = raw
            .strip_prefix("-o")
            .or_else(|| raw.strip_prefix("-O"))
            .or_else(|| raw.strip_prefix("-P"))
            .or_else(|| raw.strip_prefix("-K"))
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
        {
            return Some(expand_home_prefix(rest));
        }
        return None;
    }
    Some(expand_home_prefix(raw))
}

fn is_same_or_ancestor(candidate: &Path, base: &Path) -> bool {
    let cand = mh_core::project::canonical(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    let root = mh_core::project::canonical(base).unwrap_or_else(|_| base.to_path_buf());
    let c = norm_abs(&cand);
    let r = norm_abs(&root);
    !c.is_empty() && !r.is_empty() && (c == r || r.starts_with(&format!("{c}/")))
}

pub(super) fn check_bulk_protection(
    cfg: &Config,
    root: &Path,
    project: &Path,
    what: &str,
) -> Option<String> {
    for base in [root, project] {
        if let Some((_, locked)) = spec_lock::ancestor_of_protected(cfg, base, ".") {
            return Some(format!(
                "bulk destructive command `{what}` is blocked because this repo contains protected/spec-locked path `{locked}`."
            ));
        }
    }
    if root != project {
        if let Ok(repo_cfg) = Config::load(root) {
            if let Some((_, locked)) = spec_lock::ancestor_of_protected(&repo_cfg, root, ".") {
                return Some(format!(
                    "bulk destructive command `{what}` is blocked because this repo contains protected/spec-locked path `{locked}`."
                ));
            }
        }
    }
    None
}

pub(super) fn check_candidate_path(
    cfg: &Config,
    project: &Path,
    seg_cwd: &Path,
    harness: Option<&Path>,
    dir_mut: bool,
    cand: &str,
) -> Option<String> {
    let (root, file) = mh_core::project::file_root(Path::new(cand), seg_cwd, project);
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
    if dir_mut {
        for base in [&root, project] {
            let rel = if is_same_or_ancestor(&file, base) {
                ".".to_string()
            } else {
                crate::memory::relative_path(base, &file.to_string_lossy())
            };
            if let Some((anc, locked)) = spec_lock::ancestor_of_protected(cfg, base, &rel) {
                return Some(format!(
                    "shell directory rename/delete of `{anc}` is blocked because it contains protected/spec-locked path `{locked}`."
                ));
            }
        }
        if root != project {
            if let Ok(repo_cfg) = Config::load(&root) {
                let rel = if is_same_or_ancestor(&file, &root) {
                    ".".to_string()
                } else {
                    crate::memory::relative_path(&root, &file.to_string_lossy())
                };
                if let Some((anc, locked)) =
                    spec_lock::ancestor_of_protected(&repo_cfg, &root, &rel)
                {
                    return Some(format!(
                        "shell directory rename/delete of `{anc}` is blocked because it contains protected/spec-locked path `{locked}`."
                    ));
                }
            }
        }
    }
    if let Some((pat, rel, src)) =
        matched_protection(cfg, &root, &file).or_else(|| matched_protection(cfg, project, &file))
    {
        return Some(format!(
            "shell write to `{rel}` is blocked by {src} (`{pat}`); take changes to protected files to the owner."
        ));
    }
    if root != project {
        if let Ok(repo_cfg) = Config::load(&root) {
            if let Some((pat, rel, src)) = matched_protection(&repo_cfg, &root, &file) {
                return Some(format!(
                    "shell write to `{rel}` is blocked by {src} (`{pat}`); take changes to protected files to the owner."
                ));
            }
        }
    }
    None
}

/// Returns `true` when `effective_cwd` or `project` is the `Legatus` crate repo
/// so omitted-`-p` `cargo run`/`cargo r` inside `Legatus` is blocked for sub-agents (`MR2-S-1`).
pub(super) fn repo_is_legatus(effective_cwd: &Path, project: &Path) -> bool {
    for dir in [effective_cwd, project] {
        if dir
            .file_name()
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("legatus"))
        {
            return true;
        }
        if let Ok(toml) = std::fs::read_to_string(dir.join("Cargo.toml")) {
            if toml.lines().any(|l| {
                let t = l.trim().replace(' ', "");
                t.eq_ignore_ascii_case("name=\"legatus\"")
            }) {
                return true;
            }
        }
    }
    false
}
