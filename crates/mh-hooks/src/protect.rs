//! Protected files (`brief.protected`): guards, allow-lists, a gate's own
//! tables, which a lead must never brief an edit to. A project's own
//! `.mem-harness/harness.json` may set the list (it knows its guards), but
//! only as path patterns ([`mh_core::config::valid_path_pattern`]), shown as
//! code: a project file cannot put prose into text the model reads.

use mh_core::Config;
use std::path::Path;

/// Most patterns shown; the rest are counted.
const SHOWN: usize = 12;

/// If `file` matches a `brief.protected` pattern relative to `project`,
/// returns `Some((pattern, relative_path))` so `PreToolUse` and `SubagentStop`
/// actively deny/flag writes to protected files.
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
    if rel.is_empty() || rel.starts_with('/') || rel.as_bytes().get(1) == Some(&b':') {
        return None;
    }
    cfg.brief
        .protected
        .iter()
        .find(|pat| mh_core::config::path_matches(pat, &rel))
        .map(|pat| (pat.as_str(), rel))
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
    fn protected_matches_normalized_and_windows_case_variants() {
        let mut cfg = Config::builtin();
        cfg.brief.protected = vec!["ci/gate/*.toml".into(), "tests/guard_allow.rs".into()];
        let proj = std::env::temp_dir().join(format!("mh-prot-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&proj);

        assert!(matched_pattern(&cfg, &proj, Path::new("ci/gate/policy.toml")).is_some());
        assert!(matched_pattern(&cfg, &proj, Path::new("ci/sub/../gate/policy.toml")).is_some());
        assert!(matched_pattern(&cfg, &proj, &proj.join("ci/gate/policy.toml")).is_some());

        #[cfg(windows)]
        {
            assert!(matched_pattern(&cfg, &proj, Path::new("CI/GATE/POLICY.TOML")).is_some());
            assert!(matched_pattern(
                &cfg,
                &proj,
                &proj.join("CI").join("GATE").join("POLICY.TOML")
            )
            .is_some());
            let upper_abs = proj.to_string_lossy().to_uppercase() + "\\CI\\GATE\\POLICY.TOML";
            assert!(matched_pattern(&cfg, &proj, Path::new(&upper_abs)).is_some());

            // Windows NTFS trailing dots, trailing spaces, ADS, and verbatim prefixes.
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
                Path::new(r"C:\proj\CI\GATE\POLICY.TOML.::$DATA")
            )
            .is_some());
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

            // Single-letter root protected file with ADS must not be mistaken for a drive letter.
            let mut single = Config::builtin();
            single.brief.protected = vec!["a".into()];
            assert!(matched_pattern(&single, &proj, Path::new("a::$DATA")).is_some());
            assert!(matched_pattern(&single, &proj, Path::new("./a:ads")).is_some());
        }
        #[cfg(target_os = "macos")]
        {
            // macOS APFS default case-insensitive variants and symlinked /var vs /private/var paths.
            assert!(matched_pattern(&cfg, &proj, Path::new("CI/GATE/POLICY.TOML")).is_some());
            assert!(matched_pattern(
                &cfg,
                &proj,
                &proj.join("CI").join("GATE").join("POLICY.TOML")
            )
            .is_some());
            let canon = proj.canonicalize().unwrap();
            let upper_abs = format!(
                "{}/CI/GATE/POLICY.TOML",
                canon.to_string_lossy().to_uppercase()
            );
            assert!(matched_pattern(&cfg, &canon, Path::new(&upper_abs)).is_some());
            // Symlinked /var path matched against canonical /private/var root even for a new file.
            assert!(matched_pattern(
                &cfg,
                &canon,
                &proj.join("ci").join("gate").join("new_policy.toml")
            )
            .is_some());
        }
        let _ = std::fs::remove_dir_all(&proj);
    }
}
