//! Git-specific shell-guard helpers: dangerous `GIT_*` environment variables,
//! dangerous `git -c` / `--config-env` / `--exec-path=` code-execution checks,
//! subcommand parsing, `-C` cwd tracking, and pathspec extraction
//! (`C2-RT-6`, `MR2-S-1`, `MR2-L-1`).

use super::shell_lex::{
    cmd_stem, expand_home_prefix, strip_posix_backslash_escapes, unescape_subcmd_token, Segment,
    Tok,
};
use std::path::{Path, PathBuf};

/// Returns `true` when `name` is a code-executing or config-injecting `GIT_*`
/// environment variable (`MR2-S-1`).
pub(super) fn is_dangerous_git_env_var(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_CONFIG_COUNT"
            | "GIT_CONFIG_PARAMETERS"
            | "GIT_EXTERNAL_DIFF"
            | "GIT_SSH_COMMAND"
            | "GIT_SSH"
            | "GIT_EXEC_PATH"
            | "GIT_EDITOR"
            | "GIT_PAGER"
            | "GIT_ASKPASS"
            | "GIT_TEMPLATE_DIR"
    ) || upper.starts_with("GIT_CONFIG_KEY_")
        || upper.starts_with("GIT_CONFIG_VALUE_")
}

fn env_var_lhs_from_token(raw: &str) -> Option<&str> {
    let t = raw.trim();
    if let Some(rest) = t
        .strip_prefix("$env:")
        .or_else(|| t.strip_prefix("$ENV:"))
        .or_else(|| {
            t.get(..5)
                .filter(|p| p.eq_ignore_ascii_case("$env:"))
                .map(|_| &t[5..])
        })
    {
        return Some(rest.split_once('=').map_or(rest, |(k, _)| k).trim());
    }
    let (lhs, _) = t.split_once('=')?;
    let k = lhs.trim();
    (!k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).then_some(k)
}

/// Detect dangerous `GIT_*` environment assignments in leading prefix tokens
/// (`GIT_CONFIG_COUNT=1 ... git status`, `env GIT_EXTERNAL_DIFF=x git diff`)
/// or in standalone `export` / `set` / `$env:` assignment segments (`MR2-S-1`).
pub(super) fn segment_dangerous_git_env_assign(seg: &Segment, ci: Option<usize>) -> Option<String> {
    let prefix_end = ci.unwrap_or(seg.tokens.len());
    for tok in &seg.tokens[..prefix_end] {
        if let Some(k) = env_var_lhs_from_token(&tok.text) {
            if is_dangerous_git_env_var(k) {
                return Some(k.to_ascii_uppercase());
            }
        }
    }
    if let Some(first) = seg.tokens.first() {
        let t0 = first.text.trim();
        if let Some(k) = env_var_lhs_from_token(t0) {
            if is_dangerous_git_env_var(k) {
                return Some(k.to_ascii_uppercase());
            }
        }
        let stem0 = cmd_stem(t0);
        if matches!(stem0.as_str(), "export" | "set") {
            for tok in &seg.tokens[1..] {
                if let Some(k) = env_var_lhs_from_token(&tok.text) {
                    if is_dangerous_git_env_var(k) {
                        return Some(k.to_ascii_uppercase());
                    }
                }
            }
        }
    }
    None
}

fn is_dangerous_git_config_key(raw_pair: &str) -> Option<String> {
    let key = raw_pair
        .split_once('=')
        .map_or(raw_pair, |(k, _)| k)
        .trim()
        .trim_matches(|c| matches!(c, '\'' | '"'))
        .to_ascii_lowercase();
    let blocked = matches!(
        key.as_str(),
        "core.editor"
            | "core.fsmonitor"
            | "core.pager"
            | "core.sshcommand"
            | "core.hookspath"
            | "core.askpass"
            | "core.alternaterefscommand"
            | "diff.external"
            | "sequence.editor"
            | "include.path"
            | "gpg.program"
            | "gpg.ssh.program"
            | "uploadpack.packobjectshook"
    ) || key.starts_with("alias.")
        || key.starts_with("credential.")
        || key.starts_with("filter.")
        || key.starts_with("includeif.")
        || key.starts_with("pager.")
        || (key.starts_with("gpg.") && key.ends_with(".program"))
        || (key.starts_with("diff.") && (key.ends_with(".textconv") || key.ends_with(".command")))
        || (key.starts_with("merge.") && key.ends_with(".driver"));
    blocked.then_some(key)
}

/// Returns `true` when `git config <tail>` modifies config (rather than purely
/// querying with `--get`/`--list` or a single key lookup).
pub(super) fn git_config_is_write(tail: &[Tok]) -> bool {
    let mut has_readonly_flag = false;
    let mut has_write_flag = false;
    let mut pos: Vec<&str> = Vec::new();
    let mut after_dd = false;
    let mut i = 0;
    while i < tail.len() {
        if tail[i].after_redir || tail[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let t = tail[i].text.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }
        if !after_dd && t == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && t.starts_with('-') {
            let low = t.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "--get"
                    | "--get-all"
                    | "--get-regexp"
                    | "--get-urlmatch"
                    | "--list"
                    | "-l"
                    | "--get-color"
                    | "--get-colorbool"
            ) {
                has_readonly_flag = true;
                i += 1;
                continue;
            }
            if matches!(
                low.as_str(),
                "--add"
                    | "--replace-all"
                    | "--unset"
                    | "--unset-all"
                    | "--rename-section"
                    | "--remove-section"
                    | "--edit"
                    | "-e"
            ) {
                has_write_flag = true;
                i += 1;
                continue;
            }
            if matches!(
                low.as_str(),
                "-f" | "--file" | "--blob" | "--type" | "--default" | "--value"
            ) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        pos.push(t);
        i += 1;
    }
    if has_write_flag {
        return true;
    }
    // Git 2.46+ subcommands: `git config set|unset|rename-section|remove-section|edit`.
    if let Some(first) = pos.first().map(|s| s.to_ascii_lowercase()) {
        if matches!(
            first.as_str(),
            "set" | "unset" | "rename-section" | "remove-section" | "edit"
        ) {
            return true;
        }
        if matches!(first.as_str(), "get" | "list") {
            return false;
        }
    }
    if has_readonly_flag {
        return false;
    }
    pos.len() >= 2
}

fn git_config_dangerous_key(tail: &[Tok]) -> Option<String> {
    if !git_config_is_write(tail) {
        return None;
    }
    let mut after_dd = false;
    let mut i = 0;
    let mut first_pos = true;
    while i < tail.len() {
        if tail[i].after_redir || tail[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let t = tail[i].text.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }
        if !after_dd && t == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && t.starts_with('-') {
            let low = t.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "-f" | "--file" | "--blob" | "--type" | "--default" | "--value"
            ) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if first_pos
            && matches!(
                t.to_ascii_lowercase().as_str(),
                "set" | "unset" | "rename-section" | "remove-section" | "edit"
            )
        {
            first_pos = false;
            i += 1;
            continue;
        }
        first_pos = false;
        if let Some(k) = is_dangerous_git_config_key(t) {
            return Some(k);
        }
        i += 1;
    }
    None
}

/// Block `git -c <k>=<v>`, `git -c<k>=<v>`, `--config-env`, `--exec-path=...`,
/// and `git config <dangerous-key> <val>` overrides that execute arbitrary code
/// or load untrusted config files (`C2-RT-6`, `MR2-S-1`).
pub(super) fn git_dangerous_config_reason(args: &[Tok]) -> Option<String> {
    let mut i = 0usize;
    while i < args.len() {
        let t = args[i].text.trim();
        if t == "--" {
            break;
        }
        let low = t.to_ascii_lowercase();
        if low.starts_with("--exec-path=") {
            return Some(
                "git `--exec-path=...` override is blocked by built-in protection (code-execution path override)."
                    .into(),
            );
        }
        if t == "-c" {
            if let Some(next) = args.get(i + 1) {
                if let Some(k) = is_dangerous_git_config_key(&next.text) {
                    return Some(format!(
                        "git `-c {k}=...` config override is blocked by built-in protection (code-execution config key)."
                    ));
                }
            }
            i += 2;
            continue;
        }
        if let Some(attached) = t.strip_prefix("-c").filter(|s| !s.is_empty()) {
            if let Some(k) = is_dangerous_git_config_key(attached) {
                return Some(format!(
                    "git `-c{k}=...` config override is blocked by built-in protection (code-execution config key)."
                ));
            }
            i += 1;
            continue;
        }
        if t == "--config-env" {
            if let Some(next) = args.get(i + 1) {
                if let Some(k) = is_dangerous_git_config_key(&next.text) {
                    return Some(format!(
                        "git `--config-env {k}=...` config override is blocked by built-in protection."
                    ));
                }
            }
            i += 2;
            continue;
        }
        if let Some(val) = t.strip_prefix("--config-env=") {
            if let Some(k) = is_dangerous_git_config_key(val) {
                return Some(format!(
                    "git `--config-env={k}=...` config override is blocked by built-in protection."
                ));
            }
            i += 1;
            continue;
        }
        if matches!(
            t,
            "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix" | "--list-cmds"
        ) {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    if let Some((sub, tail)) = git_subcommand_and_tail(args) {
        if sub == "config" {
            if let Some(k) = git_config_dangerous_key(tail) {
                return Some(format!(
                    "git `config {k}` mutation is blocked by built-in protection (code-execution config key)."
                ));
            }
        }
    }
    None
}

/// Return `(subcommand_lower, tail_after_subcommand)` for a `git` invocation,
/// skipping git global options (`-C`, `-c`, `--git-dir`, `--work-tree`, etc.).
pub(super) fn git_subcommand_and_tail(args: &[Tok]) -> Option<(String, &[Tok])> {
    let mut i = 0;
    while i < args.len() {
        let t = args[i].text.as_str();
        if matches!(
            t,
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--config-env"
                | "--namespace"
                | "--super-prefix"
                | "--list-cmds"
        ) {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return Some((unescape_subcmd_token(t), &args[i + 1..]));
    }
    None
}

pub(super) fn git_effective_cwd(
    base: &Path,
    args: &[Tok],
    vars: &super::shell_vars::VarTable,
) -> PathBuf {
    let mut dir = base.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        let t = args[i].text.as_str();
        if t == "-C" {
            if let Some(next) = args.get(i + 1) {
                let exp = vars.expand(next.text.trim());
                let v = if next.unquoted_backslash {
                    strip_posix_backslash_escapes(&exp).unwrap_or(exp)
                } else {
                    exp
                };
                let p = PathBuf::from(expand_home_prefix(&v));
                dir = if p.is_absolute() { p } else { dir.join(p) };
            }
            i += 2;
            continue;
        }
        if let Some(inline) = t.strip_prefix("-C").filter(|s| !s.is_empty()) {
            let exp = vars.expand(inline.trim());
            let v = if args[i].unquoted_backslash {
                strip_posix_backslash_escapes(&exp).unwrap_or(exp)
            } else {
                exp
            };
            let p = PathBuf::from(expand_home_prefix(&v));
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

/// Returns `true` when `git clean` is strictly a read-only dry run (`-n`/`--dry-run`
/// without `-f`/`--force`).
pub(super) fn git_clean_is_dry_run_only(tail: &[Tok]) -> bool {
    let mut has_dry = false;
    let mut has_force = false;
    for tok in tail {
        let t = tok.text.as_str();
        if t == "--" {
            break;
        }
        if t == "--dry-run" {
            has_dry = true;
        } else if t == "--force" {
            has_force = true;
        } else if t.starts_with('-') && !t.starts_with("--") {
            if t[1..].contains('n') {
                has_dry = true;
            }
            if t[1..].contains('f') {
                has_force = true;
            }
        }
    }
    has_dry && !has_force
}

/// Returns `true` when `git reset` destroys working-tree files (`--hard` or `--merge`).
pub(super) fn git_reset_is_destructive(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        let low = t.text.to_ascii_lowercase();
        low == "--hard" || low == "--merge"
    })
}

/// Returns `true` when `git checkout` passes `-f` or `--force`.
pub(super) fn git_checkout_is_force(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        let low = t.text.to_ascii_lowercase();
        low == "-f" || low == "--force"
    })
}

/// Extract pathspec candidates from a `git` subcommand tail (`clean`, `checkout`,
/// `checkout-index`, `restore`, `rm`, `mv`), skipping non-path option values.
pub(super) fn git_pathspec_cands(sub: &str, tail: &[Tok]) -> Vec<String> {
    if sub == "config" {
        let mut out = Vec::new();
        let mut i = 0;
        while i < tail.len() {
            let t = tail[i].text.trim();
            if t == "--" {
                break;
            }
            if matches!(t, "-f" | "--file") {
                if let Some(next) = tail.get(i + 1) {
                    let v = next.text.trim();
                    if !v.is_empty() {
                        out.push(expand_home_prefix(v));
                    }
                }
                i += 2;
                continue;
            }
            if let Some(v) = t
                .strip_prefix("--file=")
                .or_else(|| t.strip_prefix("-f").filter(|s| !s.is_empty()))
            {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    out.push(expand_home_prefix(trimmed));
                }
            }
            i += 1;
        }
        return out;
    }
    if sub == "checkout" {
        if let Some(dd) = tail.iter().position(|t| t.text.trim() == "--") {
            return tail[dd + 1..]
                .iter()
                .map(|t| t.text.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect();
        }
    }
    let value_flags: &[&str] = match sub {
        "checkout" => &["-b", "-B", "--orphan", "--conflict", "--pathspec-from-file"],
        "checkout-index" => &["--prefix", "--stage"],
        "restore" => &["-s", "--source", "--conflict", "--pathspec-from-file"],
        "clean" => &["-e", "--exclude"],
        _ => &[],
    };
    let mut out = Vec::new();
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
            if !t.contains('=') && value_flags.iter().any(|f| f == &t) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if !t.is_empty() {
            out.push(t.to_string());
        }
        i += 1;
    }
    out
}
