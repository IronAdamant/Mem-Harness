//! Protected files (`brief.protected`) and built-in system guards.
//!
//! - `brief.protected`: guards, allow-lists, a gate's own tables. Matched by
//!   normalized path, canonicalized file path (catching Windows 8.3 short names
//!   and symlinks), and OS file identity (catching hard links).
//! - Built-in `<os-home>/.config/sigillum/` guard: denies file-tool and shell
//!   writes under the user's signers directory regardless of project config.
//! - Built-in gate record, `gate waive`, sub-agent `measure`, and `brief.protected` shell guards.

pub mod shell;
mod shell_bulk;
mod shell_classify;
mod shell_deobf;
mod shell_expand;
mod shell_git;
mod shell_guards;
mod shell_lex;
mod shell_obf;
mod shell_ps;
mod shell_ps_vars;
mod shell_script;
mod shell_script_cues;
mod shell_script_deobf;
mod shell_vars;
mod shell_vars_resolve;
pub mod spec_lock;
pub use shell::{
    is_shell_gate_waive, shell_command_denial, shell_command_denial_for, strip_shell_escapes,
};
pub use spec_lock::{
    ancestor_of_locked, effective_patterns, load_spec_lock_paths, summary as spec_lock_summary,
    SpecLockSummary,
};

use mh_core::Config;
use std::path::{Path, PathBuf};

/// Most patterns shown; the rest are counted.
const SHOWN: usize = 12;

pub(crate) fn norm_abs(p: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    let s = p.to_string_lossy().replace('\\', "/");
    let s = s
        .strip_prefix("//?/UNC/")
        .map(|r| format!("//{r}"))
        .or_else(|| s.strip_prefix("//?/").map(str::to_string))
        .unwrap_or(s);
    for part in s.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            x => {
                let seg = mh_core::config::normalize_match_path(x)
                    .trim_matches('/')
                    .to_string();
                if !seg.is_empty() {
                    parts.push(seg);
                }
            }
        }
    }
    let joined = parts.join("/");
    if cfg!(any(windows, target_os = "macos")) {
        joined.to_lowercase()
    } else {
        joined
    }
}

/// Resolve `file` as far as it exists on disk (including canonicalizing existing
/// files AND iteratively following dangling symlinks so links pointing to
/// non-existent protected targets like `.sigillum/allowlist.json` are caught).
fn resolve_file(project: &Path, file: &Path) -> PathBuf {
    let mut cur = if file.is_absolute() {
        file.to_path_buf()
    } else {
        project.join(file)
    };
    for _ in 0..16 {
        let Ok(meta) = std::fs::symlink_metadata(&cur) else {
            break;
        };
        if !meta.file_type().is_symlink() {
            break;
        }
        let Ok(target) = std::fs::read_link(&cur) else {
            break;
        };
        cur = if target.is_absolute() {
            target
        } else {
            cur.parent().unwrap_or(project).join(target)
        };
    }
    mh_core::project::file_root_with(&cur, project, project, false).1
}

/// Enumerate existing files inside `project` matching `pat` (bounded depth/count)
/// so hard links to protected files can be caught by OS file identity.
fn existing_protected_targets(project: &Path, pat: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !pat.contains(['*', '?']) {
        let p = project.join(pat);
        if p.is_file() {
            out.push(p);
        }
        return out;
    }
    let static_prefix = pat
        .split(['*', '?'])
        .next()
        .unwrap_or("")
        .rsplit_once('/')
        .map(|(d, _)| d)
        .unwrap_or("");
    let start = if static_prefix.is_empty() {
        project.to_path_buf()
    } else {
        project.join(static_prefix)
    };
    if !start.is_dir() {
        return out;
    }
    let mut stack = vec![start];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        if visited >= 2000 {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited += 1;
            if visited >= 2000 {
                break;
            }
            let p = entry.path();
            if p.is_dir() {
                if p.file_name().is_some_and(|n| n == ".git" || n == "target") {
                    continue;
                }
                if pat.contains("**") || pat.contains('/') {
                    stack.push(p);
                }
            } else if p.is_file() {
                let rel = mh_core::config::normalize_match_path(&crate::memory::relative_path(
                    project,
                    &p.to_string_lossy(),
                ));
                if !rel.is_empty() && mh_core::config::path_matches(pat, &rel) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Check `file` against all effective protection rules for `project`:
/// `cfg.brief.protected`, built-in `.sigillum/{spec-lock.manifest*,allowlist.json*}`,
/// and every locked path inside `<project>/.sigillum/spec-lock.manifest` — using
/// normalized path, canonicalized path (Windows 8.3 short names & symlinks), and
/// OS file identity (hard links).
///
/// Returns `Some((pattern, matched_rel_path, source_label))`.
pub fn matched_protection(
    cfg: &Config,
    project: &Path,
    file: &Path,
) -> Option<(String, String, &'static str)> {
    let raw = file.to_string_lossy();
    let rel = mh_core::config::normalize_match_path(&crate::memory::relative_path(project, &raw));
    // C2-CB-3: when `.sigillum/spec-lock.manifest` exists and is damaged,
    // fail closed on ALL protected checks instead of falling open to `[]`.
    if spec_lock::damaged_denial(project).is_some() {
        let shown = if rel.is_empty() {
            raw.into_owned()
        } else {
            rel
        };
        return Some((
            spec_lock::SPEC_LOCK_MANIFEST.to_string(),
            shown,
            "spec-lock.manifest (damaged; fail-closed)",
        ));
    }
    let patterns = spec_lock::effective_patterns(cfg, project);
    if patterns.is_empty() {
        return None;
    }
    if !rel.is_empty() && !rel.starts_with('/') && rel.as_bytes().get(1) != Some(&b':') {
        if let Some((pat, src)) = patterns
            .iter()
            .find(|(pat, _)| mh_core::config::path_matches(pat, &rel))
        {
            return Some((pat.clone(), rel, *src));
        }
        // Shell wildcard candidate (e.g. `.sigillum/spec-lock.manifes*`, `ci/gate/*`):
        // fail closed if the wildcard overlaps any protected pattern or existing target.
        if spec_lock::has_shell_wildcard(&rel) {
            for (pat, src) in &patterns {
                if !spec_lock::has_shell_wildcard(pat) {
                    if spec_lock::shell_glob_matches(&rel, pat) {
                        return Some((pat.clone(), rel, *src));
                    }
                    continue;
                }
                let sample = pat.replace(['*', '?'], "x");
                if spec_lock::shell_glob_matches(&rel, &sample) {
                    return Some((pat.clone(), rel, *src));
                }
                for candidate in existing_protected_targets(project, pat) {
                    let cand_rel = mh_core::config::normalize_match_path(
                        &crate::memory::relative_path(project, &candidate.to_string_lossy()),
                    );
                    if !cand_rel.is_empty() && spec_lock::shell_glob_matches(&rel, &cand_rel) {
                        return Some((pat.clone(), cand_rel, *src));
                    }
                }
            }
        }
    }
    let resolved = resolve_file(project, file);
    let res_rel = mh_core::config::normalize_match_path(&crate::memory::relative_path(
        project,
        &resolved.to_string_lossy(),
    ));
    if !res_rel.is_empty() && !res_rel.starts_with('/') && res_rel.as_bytes().get(1) != Some(&b':')
    {
        if let Some((pat, src)) = patterns
            .iter()
            .find(|(pat, _)| mh_core::config::path_matches(pat, &res_rel))
        {
            return Some((pat.clone(), res_rel, *src));
        }
    }
    if let Some(target_id) = mh_sys::file_identity(&resolved) {
        for (pat, src) in &patterns {
            for candidate in existing_protected_targets(project, pat) {
                if mh_sys::file_identity(&candidate) == Some(target_id) {
                    let cand_rel = mh_core::config::normalize_match_path(
                        &crate::memory::relative_path(project, &candidate.to_string_lossy()),
                    );
                    let shown = if cand_rel.is_empty() {
                        candidate.to_string_lossy().into_owned()
                    } else {
                        cand_rel
                    };
                    return Some((pat.clone(), shown, *src));
                }
            }
        }
    }
    None
}

/// If `file` matches a `brief.protected` pattern relative to `project`
/// (by normalized path, canonicalized path including Windows 8.3 short names,
/// or OS file identity for hard links), returns `Some((pattern, matched_path))`.
pub fn matched_pattern<'a>(
    cfg: &'a Config,
    project: &Path,
    file: &Path,
) -> Option<(&'a str, String)> {
    if cfg.brief.protected.is_empty() {
        return None;
    }
    let raw = file.to_string_lossy();
    let rel = mh_core::config::normalize_match_path(&crate::memory::relative_path(project, &raw));
    if !rel.is_empty() && !rel.starts_with('/') && rel.as_bytes().get(1) != Some(&b':') {
        if let Some(pat) = cfg
            .brief
            .protected
            .iter()
            .find(|pat| mh_core::config::path_matches(pat, &rel))
        {
            return Some((pat.as_str(), rel));
        }
    }
    // Canonicalize existing file (resolves Windows 8.3 short names and symlinks).
    let resolved = resolve_file(project, file);
    let res_rel = mh_core::config::normalize_match_path(&crate::memory::relative_path(
        project,
        &resolved.to_string_lossy(),
    ));
    if !res_rel.is_empty() && !res_rel.starts_with('/') && res_rel.as_bytes().get(1) != Some(&b':')
    {
        if let Some(pat) = cfg
            .brief
            .protected
            .iter()
            .find(|pat| mh_core::config::path_matches(pat, &res_rel))
        {
            return Some((pat.as_str(), res_rel));
        }
    }
    // Hard-link check via OS file identity (volume+index on Windows, dev+ino on Unix).
    if let Some(target_id) = mh_sys::file_identity(&resolved) {
        for pat in &cfg.brief.protected {
            for candidate in existing_protected_targets(project, pat) {
                if mh_sys::file_identity(&candidate) == Some(target_id) {
                    let cand_rel = mh_core::config::normalize_match_path(
                        &crate::memory::relative_path(project, &candidate.to_string_lossy()),
                    );
                    let shown = if cand_rel.is_empty() {
                        candidate.to_string_lossy().into_owned()
                    } else {
                        cand_rel
                    };
                    return Some((pat.as_str(), shown));
                }
            }
        }
    }
    None
}

/// Candidate `<home>/.config/sigillum` directories: OS-recorded account home
/// (ignoring `HOME`/`USERPROFILE` overrides) plus env home if different.
pub fn sigillum_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for h in [mh_sys::os_home_dir(), mh_core::project::home()]
        .into_iter()
        .flatten()
    {
        let raw = mh_core::project::canonical(&h)
            .unwrap_or(h)
            .join(".config")
            .join("sigillum");
        let resolved =
            crate::memory::canonicalize_existing_ancestor(&raw).unwrap_or_else(|| raw.clone());
        for cand in [raw, resolved] {
            if !dirs
                .iter()
                .any(|d: &PathBuf| norm_abs(d) == norm_abs(&cand))
            {
                dirs.push(cand);
            }
        }
    }
    dirs
}

/// Built-in deny check for any path inside `<home>/.config/sigillum/`
/// (or a hard link to a file inside it, such as `allowed_signers`),
/// whatever the project's config says.
pub fn is_sigillum_config_path(file: &Path) -> bool {
    let resolved =
        crate::memory::canonicalize_existing_ancestor(file).unwrap_or_else(|| file.to_path_buf());
    let f_norm = norm_abs(&resolved);
    let f_id = mh_sys::file_identity(&resolved);
    for dir in sigillum_dirs() {
        let d_norm = norm_abs(&dir);
        if !d_norm.is_empty() && (f_norm == d_norm || f_norm.starts_with(&format!("{d_norm}/"))) {
            return true;
        }
        if let Some(id) = f_id {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for entry in rd.flatten() {
                    if mh_sys::file_identity(&entry.path()) == Some(id) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// The brief's line for `brief.protected`, or nothing when it is empty.
pub fn lines(cfg: &Config) -> Vec<String> {
    let list = &cfg.brief.protected;
    if list.is_empty() {
        return Vec::new();
    }
    let shown: Vec<String> = list.iter().take(SHOWN).map(|p| format!("`{p}`")).collect();
    let more = list.len().saturating_sub(SHOWN);
    let tail = if more > 0 {
        format!(" (+{more} more in brief.protected)")
    } else {
        String::new()
    };
    vec![format!(
        "- Protected files: never brief or make an edit to {}{tail}; take a change there to the owner.",
        shown.join(", ")
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_files_are_listed_as_code() {
        let mut cfg = Config::builtin();
        assert!(lines(&cfg).is_empty());
        cfg.brief.protected = vec!["tests/guard_allow.rs".into(), "ci/gate/*.toml".into()];
        assert_eq!(
            lines(&cfg),
            ["- Protected files: never brief or make an edit to `tests/guard_allow.rs`, `ci/gate/*.toml`; take a change there to the owner."]
        );
    }

    #[test]
    fn hard_link_alias_to_protected_file_is_caught() {
        let mut cfg = Config::builtin();
        cfg.brief.protected = vec!["ci/gate/*.toml".into()];
        let proj = std::env::temp_dir().join(format!("mh-prot-hl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proj);
        std::fs::create_dir_all(proj.join("ci").join("gate")).unwrap();
        let target = proj.join("ci").join("gate").join("policy.toml");
        let alias = proj.join("harmless.txt");
        std::fs::write(&target, "strict = true\n").unwrap();
        if std::fs::hard_link(&target, &alias).is_ok() {
            let hit = matched_pattern(&cfg, &proj, &alias);
            assert!(hit.is_some(), "hard link to protected file must be denied");
            assert_eq!(hit.unwrap().0, "ci/gate/*.toml");
        }
        let _ = std::fs::remove_dir_all(&proj);
    }

    #[test]
    fn protected_matches_normalized_and_windows_case_variants() {
        let mut cfg = Config::builtin();
        cfg.brief.protected = vec!["ci/gate/*.toml".into(), "tests/guard_allow.rs".into()];
        let proj = std::env::temp_dir().join(format!("mh-prot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&proj);
        std::fs::create_dir_all(&proj).unwrap();

        assert!(matched_pattern(&cfg, &proj, Path::new("ci/gate/policy.toml")).is_some());
        assert!(matched_pattern(&cfg, &proj, Path::new("ci/sub/../gate/policy.toml")).is_some());
        assert!(matched_pattern(&cfg, &proj, &proj.join("ci/gate/policy.toml")).is_some());

        #[cfg(windows)]
        {
            assert!(matched_pattern(&cfg, &proj, Path::new("CI/GATE/POLICY.TOML")).is_some());
            for ntfs_variant in [
                "ci/gate/policy.toml.",
                "ci/gate/policy.toml ",
                "ci/gate/policy.toml. ",
                "ci/gate/policy.toml .",
                "ci/gate./policy.toml",
                "ci/gate /policy.toml",
                "ci/gate/policy.toml::$DATA",
                "ci/gate/policy.toml:ads",
                "ci/gate/policy.toml.::$DATA",
                "ci/gate/policy.toml :$DATA",
            ] {
                let hit = matched_pattern(&cfg, &proj, Path::new(ntfs_variant));
                assert!(hit.is_some(), "must match NTFS variant {ntfs_variant}");
                assert_eq!(hit.unwrap().1, "ci/gate/policy.toml");
            }
            let synthetic_root = Path::new(r"C:\proj");
            assert!(matched_pattern(
                &cfg,
                synthetic_root,
                Path::new(r"\\?\C:\proj\CI\GATE.\POLICY.TOML.::$DATA")
            )
            .is_some());
            assert!(matched_pattern(
                &cfg,
                synthetic_root,
                Path::new(r"C:\other\CI\GATE\POLICY.TOML.::$DATA")
            )
            .is_none());
        }
        let _ = std::fs::remove_dir_all(&proj);
    }

    #[cfg(unix)]
    #[test]
    fn sigillum_config_path_matches_missing_file_through_symlinked_home() {
        let Some(home) = mh_sys::os_home_dir().or_else(mh_core::project::home) else {
            return;
        };
        let base = std::env::temp_dir().join(format!("mh-sig-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let home_link = base.join("home_link");
        std::os::unix::fs::symlink(&home, &home_link).unwrap();

        let missing = home_link
            .join(".config")
            .join("sigillum")
            .join("mh-nonexistent-allowed-signers");
        assert!(
            is_sigillum_config_path(&missing),
            "missing file under symlinked ~/.config/sigillum must be denied"
        );
        assert!(
            !is_sigillum_config_path(&home_link.join(".config").join("other").join("x")),
            "unrelated path under symlinked home must not be denied"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
