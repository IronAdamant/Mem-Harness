//! Protected files (`brief.protected`) and built-in system guards.
//!
//! - `brief.protected`: guards, allow-lists, a gate's own tables. Matched by
//!   normalized path, canonicalized file path (catching Windows 8.3 short names
//!   and symlinks), and OS file identity (catching hard links).
//! - Built-in `<os-home>/.config/sigillum/` guard: denies file-tool and shell
//!   writes under the user's signers directory regardless of project config.
//! - Built-in gate record & `gate waive` shell guard.

use mh_core::Config;
use std::path::{Path, PathBuf};

/// Most patterns shown; the rest are counted.
const SHOWN: usize = 12;

fn norm_abs(p: &Path) -> String {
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
/// files so Windows 8.3 short names and symlinks expand to their true names).
fn resolve_file(project: &Path, file: &Path) -> PathBuf {
    let joined = if file.is_absolute() {
        file.to_path_buf()
    } else {
        project.join(file)
    };
    mh_core::project::file_root_with(&joined, project, project, false).1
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
        let cand = mh_core::project::canonical(&h)
            .unwrap_or(h)
            .join(".config")
            .join("sigillum");
        if !dirs
            .iter()
            .any(|d: &PathBuf| norm_abs(d) == norm_abs(&cand))
        {
            dirs.push(cand);
        }
    }
    dirs
}

/// Built-in deny check for any path inside `<home>/.config/sigillum/`
/// (or a hard link to a file inside it, such as `allowed_signers`),
/// whatever the project's config says.
pub fn is_sigillum_config_path(file: &Path) -> bool {
    let resolved = mh_core::project::canonical(file).unwrap_or_else(|_| file.to_path_buf());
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

/// Check a shell command for prohibited operations:
/// 1. Invoking `mem-harness gate waive` (person-only in a terminal).
/// 2. Writing to `<home>/.config/sigillum/` (the user's signers file).
/// 3. Writing to `_harness/gate/` (verdicts or waivers).
pub fn shell_command_denial(cmd: &str, harness: Option<&Path>) -> Option<String> {
    if crate::gates::is_shell_gate_waive(cmd) {
        return Some(
            "mem-harness gate waive is person-only and cannot be run by an agent; ask the user to run it in a terminal.".into(),
        );
    }
    let low = cmd.to_ascii_lowercase().replace('\\', "/");
    let looks_like_write = low.contains('>')
        || low.contains("tee ")
        || low.contains("cp ")
        || low.contains("copy ")
        || low.contains("mv ")
        || low.contains("move ")
        || low.contains("rm ")
        || low.contains("del ")
        || low.contains("remove-item")
        || low.contains("set-content")
        || low.contains("add-content")
        || low.contains("out-file")
        || low.contains("writealltext")
        || low.contains("writeallbytes")
        || low.contains("sed -i")
        || low.contains("chmod ")
        || low.contains("ln ")
        || low.contains("mklink")
        || low.contains("new-item")
        || low.contains("truncate");
    if !looks_like_write {
        return None;
    }
    if low.contains(".config/sigillum") || low.contains("allowed_signers") {
        return Some(
            "writes under ~/.config/sigillum/ (the user's signers file) are blocked by built-in protection; only the user may edit allowed_signers.".into(),
        );
    }
    if low.contains("/_harness/gate/") || low.contains("/gate/waivers") {
        return Some(
            "writes to mem-harness gate records/waivers are blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
        );
    }
    if let Some(h) = harness {
        let gate_dir = norm_abs(&h.join(crate::verdict::DIR));
        if !gate_dir.is_empty() && low.contains(&gate_dir) {
            return Some(
                "writes to mem-harness gate records/waivers are blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
            );
        }
    }
    None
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
    fn sigillum_config_and_shell_writes_are_denied() {
        if let Some(home) = mh_sys::os_home_dir().or_else(mh_core::project::home) {
            let signers = home
                .join(".config")
                .join("sigillum")
                .join("allowed_signers");
            assert!(is_sigillum_config_path(&signers));
            let other = home.join(".config").join("other").join("file.txt");
            assert!(!is_sigillum_config_path(&other));
        }
        assert!(
            shell_command_denial("echo key >> ~/.config/sigillum/allowed_signers", None).is_some()
        );
        assert!(shell_command_denial(
            "mem-harness gate waive --worktree . --base a --head b --reason ok",
            None
        )
        .is_some());
        assert!(shell_command_denial("cat ~/.config/sigillum/allowed_signers", None).is_none());
        assert!(shell_command_denial("cargo test", None).is_none());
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
}
