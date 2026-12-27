//! Spec-Lock Manifest (`.sigillum/spec-lock.manifest`) and out-of-band signed
//! allowlist (`.sigillum/allowlist.json`) protection rules (Ideas 1.1 & 1.4).
//!
//! Automatically ingests locked spec paths from `<repo>/.sigillum/spec-lock.manifest`
//! into `PreToolUse` protection without duplicating them in `brief.protected`,
//! blocks edits to the manifest/allowlist and their detached `.sig` files,
//! blocks renames/deletions of ancestor directories containing locked spec files,
//! and blocks shell invocations of human-only out-of-band CLI commands
//! (`sigillum spec-lock init|apply-unlock` and `adsertio defer`).

use mh_core::config::{normalize_match_path, path_matches};
use mh_core::Config;
use std::path::Path;

/// Repo-relative path to the Sigillum Spec-Lock manifest.
pub const SPEC_LOCK_MANIFEST: &str = ".sigillum/spec-lock.manifest";
/// Repo-relative path to the hardcoded signed allowlist.
pub const ALLOWLIST_JSON: &str = ".sigillum/allowlist.json";

/// Built-in repo-relative patterns unconditionally protected on every repository.
pub const BUILTIN_SIGILLUM_REPO_PATTERNS: &[&str] = &[
    ".sigillum/spec-lock.manifest",
    ".sigillum/spec-lock.manifest.*",
    ".sigillum/allowlist.json",
    ".sigillum/allowlist.json.*",
];

/// Summary of `.sigillum/spec-lock.manifest` and `.sigillum/allowlist.json` state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpecLockSummary {
    pub configured: bool,
    pub locked_count: usize,
    pub has_manifest_sig: bool,
    pub has_allowlist: bool,
    pub has_allowlist_sig: bool,
    pub damaged: bool,
    pub error: Option<String>,
}

const SPEC_LOCK_HEADER: &str = "# sigillum-spec-lock-v1";

fn is_valid_sha256_c1_stamp(stamp: &str) -> bool {
    stamp
        .strip_prefix("sha256-c1:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Parse `.sigillum/spec-lock.manifest` into `(stamp, rel_path)` pairs and an
/// optional format damage reason.
fn parse_spec_lock_entries_checked(text: &str) -> (Vec<(String, String)>, Option<String>) {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut saw_header = false;
    let mut bad_lines: Vec<usize> = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if !saw_header {
            if line == SPEC_LOCK_HEADER {
                saw_header = true;
                continue;
            }
            return (
                Vec::new(),
                Some(format!(
                    "missing required `{SPEC_LOCK_HEADER}` header on line {}",
                    idx + 1
                )),
            );
        }
        if line.starts_with('#') {
            continue;
        }
        let Some((stamp, rest)) = line.split_once(char::is_whitespace) else {
            bad_lines.push(idx + 1);
            continue;
        };
        if !is_valid_sha256_c1_stamp(stamp) {
            bad_lines.push(idx + 1);
            continue;
        }
        let rel = normalize_match_path(rest.trim());
        if rel.is_empty()
            || rel.starts_with('/')
            || rel.starts_with("//")
            || rel.as_bytes().get(1) == Some(&b':')
            || rel.split('/').any(|seg| seg == "..")
        {
            bad_lines.push(idx + 1);
            continue;
        }
        if !out.iter().any(|(_, p)| p == &rel) {
            out.push((stamp.to_string(), rel));
        }
    }
    if !saw_header {
        return (
            Vec::new(),
            Some(format!("empty or missing `{SPEC_LOCK_HEADER}` header")),
        );
    }
    let err = (!bad_lines.is_empty()).then(|| {
        let nums: Vec<String> = bad_lines.iter().take(5).map(|n| n.to_string()).collect();
        format!(
            "invalid spec-lock entry format on line(s) {} (expected `sha256-c1:<64 hex> <rel_path>`)",
            nums.join(", ")
        )
    });
    (out, err)
}

/// Strictly validate `.sigillum/spec-lock.manifest`: requires `# sigillum-spec-lock-v1`
/// header on the first non-empty line and `sha256-c1:<64 hex> <rel_path>` entries
/// (`C1-CB-7`). Returns `(valid_paths, optional_damage_reason)`.
pub fn parse_spec_lock_manifest_checked(text: &str) -> (Vec<String>, Option<String>) {
    let (entries, err) = parse_spec_lock_entries_checked(text);
    (entries.into_iter().map(|(_, p)| p).collect(), err)
}

fn is_windows_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Verify every locked path's on-disk `sha256-c1` hash via embedded
/// `mh_core::velum::stamp`, walking every relative component inside `project`
/// to reject symlinked/reparse intermediate directories or leaf files,
/// confirming canonical containment inside `project`, checking per-file size
/// before opening, and enforcing an aggregate 64 MiB read budget.
pub fn verify_spec_lock_entries(project: &Path, entries: &[(String, String)]) -> Option<String> {
    use std::io::Read;
    const MAX_LOCKED_FILE_BYTES: u64 = 16 * 1024 * 1024;
    const MAX_TOTAL_LOCKED_BYTES: u64 = 64 * 1024 * 1024;

    if entries.is_empty() {
        return None;
    }
    // Canonicalize `project` itself once (resolving any OS-level `/tmp`, `/var`,
    // `/etc` macOS prefix symlinks on the root ONLY — never inside `rel`).
    let canon_project = match std::fs::canonicalize(project) {
        Ok(c) => c,
        Err(e) => {
            return Some(format!(
                "project root `{}` cannot be canonicalized for spec-lock verification: {e}",
                project.display()
            ));
        }
    };
    // Pass 1: validate every component of every entry (symlink/reparse rejection,
    // canonical containment, per-file 16 MiB cap, and aggregate 64 MiB metadata
    // budget) BEFORE opening or reading any file on disk.
    let mut validated: Vec<(&str, &str, std::path::PathBuf)> = Vec::with_capacity(entries.len());
    let mut total_meta_bytes: u64 = 0;

    for (stamp_str, rel) in entries {
        let comps: Vec<_> = Path::new(rel).components().collect();
        if comps.is_empty() {
            return Some(format!("locked file `{rel}` has an empty path"));
        }
        let mut cur = canon_project.clone();
        for (idx, comp) in comps.iter().enumerate() {
            let std::path::Component::Normal(part) = comp else {
                return Some(format!(
                    "locked file `{rel}` contains disallowed path component"
                ));
            };
            cur.push(part);
            let meta = match std::fs::symlink_metadata(&cur) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Some(format!("locked file `{rel}` is missing on disk"));
                }
                Err(e) => {
                    return Some(format!("locked file `{rel}` cannot be inspected: {e}"));
                }
            };
            if meta.file_type().is_symlink() || is_windows_reparse_point(&meta) {
                return Some(format!(
                    "locked file `{rel}` traverses symlink or reparse component `{}`",
                    part.to_string_lossy()
                ));
            }
            let is_last = idx + 1 == comps.len();
            if !is_last {
                if !meta.file_type().is_dir() {
                    return Some(format!(
                        "locked file `{rel}` has non-directory intermediate component `{}`",
                        part.to_string_lossy()
                    ));
                }
                continue;
            }
            if !meta.file_type().is_file() {
                return Some(format!(
                    "locked file `{rel}` is a symlink or non-regular file"
                ));
            }
            if meta.len() > MAX_LOCKED_FILE_BYTES {
                return Some(format!(
                    "locked file `{rel}` exceeds 16 MiB verification limit ({} bytes)",
                    meta.len()
                ));
            }
            total_meta_bytes = total_meta_bytes.saturating_add(meta.len());
            if total_meta_bytes > MAX_TOTAL_LOCKED_BYTES {
                return Some(format!(
                    "spec-lock aggregate verification budget exceeded (>{} MiB) at `{rel}`",
                    MAX_TOTAL_LOCKED_BYTES / (1024 * 1024)
                ));
            }
        }
        let canon_full = match std::fs::canonicalize(&cur) {
            Ok(c) => c,
            Err(e) => {
                return Some(format!("locked file `{rel}` cannot be canonicalized: {e}"));
            }
        };
        if !canon_full.starts_with(&canon_project) {
            return Some(format!("locked file `{rel}` resolves outside project root"));
        }
        validated.push((stamp_str.as_str(), rel.as_str(), canon_full));
    }

    // Pass 2: bounded read + sha256-c1 verification enforcing actual read budget.
    let mut total_read_bytes: u64 = 0;
    for (stamp_str, rel, canon_full) in validated {
        let file = match std::fs::File::open(&canon_full) {
            Ok(f) => f,
            Err(e) => {
                return Some(format!("locked file `{rel}` is unreadable: {e}"));
            }
        };
        let remaining = MAX_TOTAL_LOCKED_BYTES.saturating_sub(total_read_bytes);
        let read_cap = MAX_LOCKED_FILE_BYTES.min(remaining);
        let mut buf = Vec::new();
        if let Err(e) = file.take(read_cap + 1).read_to_end(&mut buf) {
            return Some(format!("locked file `{rel}` could not be read: {e}"));
        }
        if buf.len() as u64 > MAX_LOCKED_FILE_BYTES {
            return Some(format!(
                "locked file `{rel}` exceeds 16 MiB verification limit"
            ));
        }
        total_read_bytes = total_read_bytes.saturating_add(buf.len() as u64);
        if total_read_bytes > MAX_TOTAL_LOCKED_BYTES {
            return Some(format!(
                "spec-lock aggregate verification budget exceeded (>{} MiB) at `{rel}`",
                MAX_TOTAL_LOCKED_BYTES / (1024 * 1024)
            ));
        }
        let expected = match mh_core::velum::stamp::Stamp::parse(stamp_str) {
            Ok(s) => s,
            Err(e) => {
                return Some(format!("locked file `{rel}` has invalid stamp: {e}"));
            }
        };
        match mh_core::velum::stamp::verify(&buf, &expected) {
            Ok(verdict) if verdict.matches => {}
            Ok(verdict) => {
                return Some(format!(
                    "locked file `{rel}` hash mismatch (expected {stamp_str}, got {})",
                    verdict.actual
                ));
            }
            Err(e) => {
                return Some(format!(
                    "locked file `{rel}` failed sha256-c1 canonicalisation: {e}"
                ));
            }
        }
    }
    None
}

/// Parse `<project>/.sigillum/spec-lock.manifest` and return normalized
/// repo-relative locked file paths.
///
/// Format per Idea 1.1:
/// ```text
/// # sigillum-spec-lock-v1
/// sha256-c1:<64 hex>  specs/auth.spec.md
/// ```
/// Rejects path escapes (`..`) and absolute paths fail-closed.
fn read_manifest_regular_bounded(manifest: &Path) -> Result<Option<String>, String> {
    use std::io::Read;
    if let Some(parent) = manifest.parent() {
        if let Ok(pm) = std::fs::symlink_metadata(parent) {
            if pm.file_type().is_symlink() || is_windows_reparse_point(&pm) {
                return Err(
                    "`.sigillum` directory is a symlink or reparse point; refusing fail-closed"
                        .into(),
                );
            }
        }
    }
    let meta = match std::fs::symlink_metadata(manifest) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot stat `.sigillum/spec-lock.manifest`: {e}")),
    };
    if meta.file_type().is_symlink()
        || is_windows_reparse_point(&meta)
        || !meta.file_type().is_file()
    {
        return Err(
            "`.sigillum/spec-lock.manifest` is a symlink or non-regular file (FIFO/device); refusing fail-closed"
                .into(),
        );
    }
    const MAX_BYTES: u64 = 1024 * 1024;
    let f = std::fs::File::open(manifest)
        .map_err(|e| format!("unreadable `.sigillum/spec-lock.manifest`: {e}"))?;
    let mut buf = Vec::new();
    f.take(MAX_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("unreadable `.sigillum/spec-lock.manifest`: {e}"))?;
    if buf.len() as u64 > MAX_BYTES {
        return Err("`.sigillum/spec-lock.manifest` exceeds 1 MiB limit".into());
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| format!("`.sigillum/spec-lock.manifest` is not valid UTF-8: {e}"))
}

pub fn load_spec_lock_paths(project: &Path) -> Vec<String> {
    let manifest = project.join(SPEC_LOCK_MANIFEST);
    let Ok(Some(text)) = read_manifest_regular_bounded(&manifest) else {
        return Vec::new();
    };
    parse_spec_lock_manifest(&text)
}

/// Pure parser for `.sigillum/spec-lock.manifest` text.
pub fn parse_spec_lock_manifest(text: &str) -> Vec<String> {
    parse_spec_lock_manifest_checked(text).0
}

/// Inspect `<project>/.sigillum/` metadata for `harness_status` and `harness_brief`.
pub fn summary(project: &Path) -> SpecLockSummary {
    let manifest = project.join(SPEC_LOCK_MANIFEST);
    let allowlist = project.join(ALLOWLIST_JSON);
    let (configured, locked_count, damaged, error) = match read_manifest_regular_bounded(&manifest)
    {
        Ok(None) => (false, 0, false, None),
        Ok(Some(text)) => {
            let (entries, parse_err) = parse_spec_lock_entries_checked(&text);
            let err = parse_err.or_else(|| verify_spec_lock_entries(project, &entries));
            (true, entries.len(), err.is_some(), err)
        }
        Err(e) => (true, 0, true, Some(e)),
    };
    SpecLockSummary {
        configured,
        locked_count,
        has_manifest_sig: project.join(format!("{SPEC_LOCK_MANIFEST}.sig")).is_file(),
        has_allowlist: allowlist.is_file(),
        has_allowlist_sig: project.join(format!("{ALLOWLIST_JSON}.sig")).is_file(),
        damaged,
        error,
    }
}

/// Fail-closed denial message when `<project>/.sigillum/spec-lock.manifest`
/// exists on disk and is damaged/unreadable (`C2-CB-3`).
pub fn damaged_denial(project: &Path) -> Option<String> {
    let s = summary(project);
    if s.configured && s.damaged {
        Some(format!(
            "Spec-Lock manifest `.sigillum/spec-lock.manifest` is damaged ({}); failing closed on all mutating file/shell tools until the owner repairs it.",
            s.error.as_deref().unwrap_or("invalid format")
        ))
    } else {
        None
    }
}

/// Effective protected patterns for `project`: `cfg.brief.protected` plus
/// built-in `.sigillum/{spec-lock.manifest*,allowlist.json*}` plus every path
/// listed in `<project>/.sigillum/spec-lock.manifest`.
pub fn effective_patterns(cfg: &Config, project: &Path) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = cfg
        .brief
        .protected
        .iter()
        .map(|p| (p.clone(), "brief.protected"))
        .collect();
    for pat in BUILTIN_SIGILLUM_REPO_PATTERNS {
        if !out.iter().any(|(p, _)| p == pat) {
            out.push(((*pat).to_string(), "sigillum-lock"));
        }
    }
    for locked in load_spec_lock_paths(project) {
        if !out.iter().any(|(p, _)| p == &locked) {
            out.push((locked, "spec-lock.manifest"));
        }
    }
    out
}

/// Returns `true` when `s` contains shell wildcard characters (`*`, `?`, `[`).
pub fn has_shell_wildcard(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

/// Segment-aware shell glob matcher (`*` non-`/`, `**` any, `?` single non-`/`,
/// `[...]` single non-`/` char class) with platform case-folding and NTFS normalization.
pub fn shell_glob_matches(glob_pat: &str, target: &str) -> bool {
    let mut pat = normalize_match_path(glob_pat);
    let mut txt = normalize_match_path(target);
    if cfg!(any(windows, target_os = "macos")) {
        pat = pat.to_lowercase();
        txt = txt.to_lowercase();
    }
    let p = pat.as_bytes();
    let t = txt.as_bytes();
    let m = t.len();
    let mut dp = vec![false; m + 1];
    dp[0] = true;
    let mut pi = 0usize;
    while pi < p.len() {
        let mut next = vec![false; m + 1];
        if p[pi] == b'*' {
            let double = pi + 1 < p.len() && p[pi + 1] == b'*';
            pi += if double { 2 } else { 1 };
            for ti in 0..=m {
                if dp[ti] {
                    next[ti] = true;
                }
                if ti > 0 && next[ti - 1] && (double || t[ti - 1] != b'/') {
                    next[ti] = true;
                }
            }
        } else if p[pi] == b'?' {
            pi += 1;
            for ti in 1..=m {
                if dp[ti - 1] && t[ti - 1] != b'/' {
                    next[ti] = true;
                }
            }
        } else if p[pi] == b'[' {
            if let Some(rel_end) = p[pi + 1..].iter().position(|&b| b == b']') {
                let cls = &p[pi + 1..pi + 1 + rel_end];
                let (neg, body) = match cls.first() {
                    Some(b'!' | b'^') => (true, &cls[1..]),
                    _ => (false, cls),
                };
                for ti in 1..=m {
                    if dp[ti - 1] && t[ti - 1] != b'/' {
                        let ch = t[ti - 1];
                        let mut hit = false;
                        let mut ci = 0;
                        while ci < body.len() {
                            if ci + 2 < body.len() && body[ci + 1] == b'-' {
                                if ch >= body[ci] && ch <= body[ci + 2] {
                                    hit = true;
                                }
                                ci += 3;
                            } else {
                                if ch == body[ci] {
                                    hit = true;
                                }
                                ci += 1;
                            }
                        }
                        if hit != neg {
                            next[ti] = true;
                        }
                    }
                }
                pi += rel_end + 2;
            } else {
                for ti in 1..=m {
                    if dp[ti - 1] && t[ti - 1] == b'[' {
                        next[ti] = true;
                    }
                }
                pi += 1;
            }
        } else {
            let want = p[pi];
            pi += 1;
            for ti in 1..=m {
                if dp[ti - 1] && t[ti - 1] == want {
                    next[ti] = true;
                }
            }
        }
        dp = next;
    }
    dp[m]
}

fn ancestor_match(target: &str, child: &str) -> bool {
    let wildcard = has_shell_wildcard(target);
    let mut cur = child;
    while let Some((parent, _)) = cur.rsplit_once('/') {
        if parent.is_empty() {
            break;
        }
        if path_matches(parent, target) || (wildcard && shell_glob_matches(target, parent)) {
            return true;
        }
        cur = parent;
    }
    false
}

fn is_repo_root_or_parent_rel(target: &str) -> bool {
    target.is_empty() || target == "." || target.split('/').all(|seg| seg == "..")
}

/// If `rel` matches the repo root (`.`, empty, `specs/..`), a parent of repo root (`..`),
/// or an ancestor directory of any locked spec path (or `.sigillum`) — directly or
/// via shell wildcard (`spec*`, `.sig*`) — returns `Some((ancestor, protected_child))`
/// so directory/bulk renames and deletions are blocked fail-closed.
pub fn ancestor_of_locked(project: &Path, rel_path: &str) -> Option<(String, String)> {
    let target = normalize_match_path(rel_path)
        .trim_end_matches('/')
        .to_string();
    let mut locked = load_spec_lock_paths(project);
    if project.join(".sigillum").exists()
        || project.join(SPEC_LOCK_MANIFEST).is_file()
        || project.join(ALLOWLIST_JSON).is_file()
    {
        locked.push(SPEC_LOCK_MANIFEST.to_string());
        locked.push(ALLOWLIST_JSON.to_string());
    }
    if is_repo_root_or_parent_rel(&target) {
        let label = if target.is_empty() {
            ".".to_string()
        } else {
            target
        };
        return locked.into_iter().next().map(|child| (label, child));
    }
    for child in locked
        .into_iter()
        .chain([SPEC_LOCK_MANIFEST.to_string(), ALLOWLIST_JSON.to_string()])
    {
        if ancestor_match(&target, &child) {
            return Some((target, child));
        }
    }
    None
}

/// [`ancestor_of_locked`] extended to cover static ancestor directories (and
/// repo-root / bulk targets) of `cfg.brief.protected` patterns as well.
pub fn ancestor_of_protected(
    cfg: &Config,
    project: &Path,
    rel_path: &str,
) -> Option<(String, String)> {
    if let Some(hit) = ancestor_of_locked(project, rel_path) {
        return Some(hit);
    }
    let target = normalize_match_path(rel_path)
        .trim_end_matches('/')
        .to_string();
    if is_repo_root_or_parent_rel(&target) {
        let label = if target.is_empty() {
            ".".to_string()
        } else {
            target
        };
        for pat in &cfg.brief.protected {
            let norm = normalize_match_path(pat);
            if !norm.is_empty() {
                return Some((label, norm));
            }
        }
        return None;
    }
    for pat in &cfg.brief.protected {
        let norm = normalize_match_path(pat);
        if !norm.is_empty() && ancestor_match(&target, &norm) {
            return Some((target, norm));
        }
    }
    None
}

/// Detect `cargo run ... -- [--project .] measure` (sub-agent attempt to invoke `mem-harness measure`).
pub fn is_cargo_run_measure(rest_lower: &[String]) -> bool {
    super::shell_guards::is_cargo_run_measure(rest_lower)
}

fn first_subcommand<'a>(args: &'a [String], value_flags: &[&str]) -> Option<&'a str> {
    super::shell_guards::skip_leading_flags(args, value_flags)
        .first()
        .map(String::as_str)
}

/// Detect shell commands invoking human-only out-of-band unlock/deferral tools
/// (`sigillum spec-lock init|apply-unlock`, `adsertio defer`) or lead-only
/// `legatus` CLI (including via `cargo run` / `cargo r` with or without `-p`)
/// from a sub-agent (`MR2-S-1`).
pub fn forbidden_cli_reason(
    stem: &str,
    rest_lower: &[String],
    is_subagent: bool,
) -> Option<String> {
    if stem == "cargo" {
        if !super::shell_guards::is_cargo_run_cmd(rest_lower) {
            return None;
        }
        let dd = rest_lower.iter().position(|t| t == "--");
        let before = dd.map_or(rest_lower, |idx| &rest_lower[..idx]);
        let after = dd.map_or(&[][..], |idx| &rest_lower[idx + 1..]);
        if is_subagent
            && (super::shell_guards::cargo_targets_crate(before, "legatus")
                || (!super::shell_guards::cargo_targets_other_crate(before, "legatus")
                    && is_legatus_subargs(after)))
        {
            return Some(
                "legatus is strictly lead-only and cannot be invoked by a sub-agent.".into(),
            );
        }
        let may_target_sigillum =
            !super::shell_guards::cargo_targets_other_crate(before, "sigillum")
                || after.iter().any(|t| t == "spec-lock");
        if may_target_sigillum && is_sigillum_mutation(after) {
            return Some(
                "sigillum spec-lock init/apply-unlock is human-only at an interactive terminal and cannot be run by an agent.".into(),
            );
        }
        if !super::shell_guards::cargo_targets_other_crate(before, "adsertio")
            && is_adsertio_defer(after)
        {
            return Some(
                "adsertio defer is human-only at an interactive terminal and cannot be run by an agent.".into(),
            );
        }
        if !super::shell_guards::cargo_targets_other_crate(before, "fabrica")
            && is_fabrica_provision(after)
        {
            return Some(
                "fabrica provision is human-only at an interactive terminal and cannot be run by an agent.".into(),
            );
        }
        return None;
    }

    if stem == "sigillum" && is_sigillum_mutation(rest_lower) {
        return Some(
            "sigillum spec-lock init/apply-unlock is human-only at an interactive terminal and cannot be run by an agent.".into(),
        );
    }
    if stem == "adsertio" && is_adsertio_defer(rest_lower) {
        return Some(
            "adsertio defer is human-only at an interactive terminal and cannot be run by an agent.".into(),
        );
    }
    if stem == "fabrica" && is_fabrica_provision(rest_lower) {
        return Some(
            "fabrica provision is human-only at an interactive terminal and cannot be run by an agent.".into(),
        );
    }
    if is_subagent && (stem == "legatus" || stem == "legatus-mcp") {
        return Some("legatus is strictly lead-only and cannot be invoked by a sub-agent.".into());
    }
    None
}

fn is_legatus_subargs(args: &[String]) -> bool {
    let sub = first_subcommand(args, super::shell_guards::MH_GLOBAL_VALUE_FLAGS);
    if matches!(sub, Some("legatus" | "legatus-mcp" | "dispatch")) {
        return true;
    }
    args.iter()
        .any(|a| a == "legatus" || a == "legatus-mcp" || a.starts_with("legatus_"))
}

fn is_sigillum_mutation(args: &[String]) -> bool {
    const VALUE_FLAGS: &[&str] = &[
        "-m",
        "--manifest",
        "--signers",
        "--repo",
        "-r",
        "--project",
        "-p",
        "--project-root",
        "--dir",
        "--workdir",
        "--cwd",
        "-c",
        "--config",
        "--output",
        "-o",
        "--key",
        "--sig",
        "--namespace",
    ];
    const READONLY_SUBS: &[&str] = &["verify", "status", "list", "ls", "show", "check", "help"];
    let top = super::shell_guards::skip_leading_flags(args, VALUE_FLAGS);
    if top.first().map(String::as_str) != Some("spec-lock") {
        return false;
    }
    let tail = &top[1..];
    match first_subcommand(tail, VALUE_FLAGS) {
        Some("init" | "apply-unlock") => true,
        Some(sub) if READONLY_SUBS.contains(&sub) => false,
        _ => tail.iter().any(|a| a == "init" || a == "apply-unlock"),
    }
}

fn is_adsertio_defer(args: &[String]) -> bool {
    const VALUE_FLAGS: &[&str] = &[
        "--repo",
        "-r",
        "--project",
        "-p",
        "--project-root",
        "--store",
        "--storage-dir",
        "--dir",
        "--workdir",
        "--cwd",
        "-c",
        "--format",
        "--config",
        "--db",
    ];
    const NON_DEFER_SUBS: &[&str] = &[
        "view", "list", "ls", "get", "claim", "verify", "ready", "doctor", "init", "status",
        "help", "check", "audit",
    ];
    match first_subcommand(args, VALUE_FLAGS) {
        Some("defer") => true,
        Some(sub) if NON_DEFER_SUBS.contains(&sub) => false,
        _ => args.iter().any(|a| a == "defer"),
    }
}

fn is_fabrica_provision(args: &[String]) -> bool {
    const VALUE_FLAGS: &[&str] = &[
        "--project-root",
        "--project",
        "-p",
        "--repo",
        "-r",
        "--category",
        "--channel",
        "--wait-ms",
    ];
    const READONLY_SUBS: &[&str] = &["ready", "probe", "audit", "baseline", "help"];
    match first_subcommand(args, VALUE_FLAGS) {
        Some("provision") => true,
        Some(sub) if READONLY_SUBS.contains(&sub) => false,
        _ => args.iter().any(|a| a == "provision"),
    }
}

#[cfg(test)]
#[path = "spec_lock_tests.rs"]
mod tests;
