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
    let rel = crate::memory::relative_path(project, &raw);
    let rel = rel.trim_start_matches("./").to_string();
    if rel.starts_with('/') || rel.as_bytes().get(1) == Some(&b':') {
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
}
