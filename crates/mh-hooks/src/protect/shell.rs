//! Shell command guards (`gate waive`, sub-agent `measure`, `~/.config/sigillum/`,
//! `_harness/gate/`, and `brief.protected`).

use super::{is_sigillum_config_path, matched_pattern, norm_abs};
use mh_core::Config;
use std::path::Path;

/// Strip PowerShell interior backtick escapes (``ga`te``) and cmd `^` escapes
/// (`ga^te`) so obfuscated commands cannot bypass shell guard token checks.
pub fn strip_shell_escapes(cmd: &str) -> String {
    cmd.chars().filter(|&c| c != '`' && c != '^').collect()
}

/// Detect a shell command attempting to invoke `mem-harness gate waive` (or
/// `gate waive`), which only a person in a terminal may run.
pub fn is_shell_gate_waive(cmd: &str) -> bool {
    let norm = strip_shell_escapes(cmd);
    let tokens: Vec<String> = norm
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        .map(|t| t.trim_matches(|c: char| matches!(c, '"' | '\'')))
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect();
    tokens.windows(2).any(|w| w[0] == "gate" && w[1] == "waive")
}

fn is_shell_measure(norm: &str) -> bool {
    let tokens: Vec<String> = norm
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')'))
        .map(|t| t.trim_matches(|c: char| matches!(c, '"' | '\'')))
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_lowercase())
        .collect();
    tokens.windows(2).any(|w| {
        let bin = w[0].rsplit(['/', '\\']).next().unwrap_or(&w[0]);
        matches!(bin, "mem-harness" | "mem-harness.exe") && w[1] == "measure"
    })
}

fn shell_looks_like_write(low: &str) -> bool {
    if low.contains('>')
        || low.contains("sed -i")
        || low.contains("writealltext")
        || low.contains("writeallbytes")
    {
        return true;
    }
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
        "chmod",
        "ln",
        "mklink",
        "fsutil",
        "truncate",
    ];
    low.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '"' | '\''))
        .filter(|t| !t.is_empty())
        .any(|tok| {
            let base = tok.rsplit('/').next().unwrap_or(tok);
            let stem = base
                .strip_suffix(".exe")
                .or_else(|| base.strip_suffix(".cmd"))
                .or_else(|| base.strip_suffix(".bat"))
                .unwrap_or(base);
            WRITE_CMDS.contains(&stem)
        })
}

fn shell_path_candidates(norm: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in norm.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')')) {
        let trimmed = raw
            .trim_start_matches(|c: char| matches!(c, '>' | '0'..='9' | '*'))
            .trim_matches(|c: char| matches!(c, '"' | '\'' | ','));
        let val = if let Some((_, rhs)) = trimmed.split_once('=') {
            rhs.trim_matches(|c: char| matches!(c, '"' | '\''))
        } else if trimmed.starts_with('-') && trimmed.contains(':') {
            trimmed
                .split_once(':')
                .map(|(_, rhs)| rhs.trim_matches(|c: char| matches!(c, '"' | '\'')))
                .unwrap_or("")
        } else {
            trimmed
        };
        if val.is_empty() || val.starts_with('-') {
            continue;
        }
        if val.contains('/') || val.contains('\\') || val.contains('.') {
            out.push(val.to_string());
        }
    }
    out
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
    let norm = strip_shell_escapes(cmd);
    if is_subagent && is_shell_measure(&norm) {
        return Some(
            "mem-harness measure is for the lead only and does not show a sub-agent figures about itself.".into(),
        );
    }
    let low = norm.to_ascii_lowercase().replace('\\', "/");
    if !shell_looks_like_write(&low) {
        return None;
    }
    if low.contains(".config/sigillum") || low.contains("allowed_signers") {
        return Some(
            "writes under ~/.config/sigillum/ (the user's signers file) are blocked by built-in protection; only the user may edit allowed_signers.".into(),
        );
    }
    if low.contains("_harness/gate/")
        || low.ends_with("_harness/gate")
        || low.contains("gate/waivers")
        || low.contains("gate/verdicts")
    {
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
    for cand in shell_path_candidates(&norm) {
        let (root, file) = mh_core::project::file_root(Path::new(&cand), cwd, project);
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
        if let Some((pat, rel)) = matched_pattern(cfg, &root, &file) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
        for cmd in [
            "echo key >> ~/.config/sigillum/allowed_signers",
            "Copy-Item foo ~/.config/sigillum/allowed_signers",
            "Move-Item foo ~/.config/sigillum/allowed_signers",
            "Rename-Item ~/.config/sigillum/allowed_signers old",
            "Clear-Content ~/.config/sigillum/allowed_signers",
            "sc ~/.config/sigillum/allowed_signers key",
            "ac ~/.config/sigillum/allowed_signers key",
            "fsutil hardlink create link.txt ~/.config/sigillum/allowed_signers",
            r"echo {} > _harness\gate\verdicts\abc.json",
            "Copy-Item foo.json _harness/gate/waivers/abc.json",
            "mem-harness ga`te wa`ive --reason x",
            "mem-harness ga^te waive --reason x",
        ] {
            assert!(
                shell_command_denial(cmd, None).is_some(),
                "expected shell deny for: {cmd}"
            );
        }
        let mut cfg = Config::builtin();
        cfg.brief.protected = vec!["ci/gate/*.toml".into()];
        let proj = Path::new(".");
        assert!(shell_command_denial_for(
            &cfg,
            proj,
            proj,
            "echo hack > ci/gate/policy.toml",
            None,
            false
        )
        .is_some());
        assert!(shell_command_denial_for(
            &cfg,
            proj,
            proj,
            "Set-Content ci/gate/policy.toml 'strict = false'",
            None,
            false
        )
        .is_some());
        assert!(shell_command_denial_for(
            &cfg,
            proj,
            proj,
            "mem-harness measure --json",
            None,
            true
        )
        .is_some());
        assert!(shell_command_denial_for(
            &cfg,
            proj,
            proj,
            "mem-harness measure --json",
            None,
            false
        )
        .is_none());
        assert!(shell_command_denial("cat ~/.config/sigillum/allowed_signers", None).is_none());
        assert!(shell_command_denial("cargo test", None).is_none());
    }
}
