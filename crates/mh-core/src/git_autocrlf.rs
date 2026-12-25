//! Pure-Rust Git `core.autocrlf` discovery for Windows `GIT_CONFIG_NOSYSTEM=1` safety
//! (`C2-E2E-1`, `MR2-S-8`, `MR2-S-15`).
//!
//! Delegates `[core] autocrlf` parsing to embedded `velum::git_config::parse_core_autocrlf`
//! (UTF-8 BOM stripping, bare boolean keys, subsection ignoring) and handles both
//! main-worktree `.git/config.worktree` (when `extensions.worktreeConfig = true`)
//! and linked-worktree `gitdir:` + `commondir` with UTF-8-safe slicing and strict
//! symlink/reparse-point plus size guards.

#[cfg(windows)]
use super::find_trusted_git;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_GITCONFIG_BYTES: u64 = crate::velum::git_config::MAX_GITCONFIG_BYTES;
const MAX_POINTER_FILE_BYTES: u64 = 4096;

/// Pure-Rust parser for `[core] autocrlf = true|false|input` inside a gitconfig
/// file. Delegates to embedded `velum::git_config::parse_core_autocrlf`, which
/// strips UTF-8 BOM, supports bare boolean `autocrlf`, ignores subsections, and
/// strictly allowlists only `true`, `false`, and `input` (`C2-E2E-1`, `MR2-S-15`).
pub fn parse_core_autocrlf(text: &str) -> Option<&'static str> {
    crate::velum::git_config::parse_core_autocrlf(text)
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn strip_gitconfig_comment(raw: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, c) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes && c == '\\' {
            escaped = true;
            continue;
        }
        if c == '"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && (c == '#' || c == ';') {
            return &raw[..i];
        }
    }
    raw
}

fn parse_extensions_worktree_entry(entry: &str, enabled: &mut bool) {
    let clean = strip_gitconfig_comment(entry).trim();
    if clean.is_empty() {
        return;
    }
    if let Some((k, v)) = clean.split_once('=') {
        if k.trim().eq_ignore_ascii_case("worktreeconfig") {
            let val = v.trim().trim_matches('"').trim();
            if val.eq_ignore_ascii_case("true")
                || val.eq_ignore_ascii_case("yes")
                || val.eq_ignore_ascii_case("on")
                || val == "1"
            {
                *enabled = true;
            } else if val.eq_ignore_ascii_case("false")
                || val.eq_ignore_ascii_case("no")
                || val.eq_ignore_ascii_case("off")
                || val == "0"
            {
                *enabled = false;
            }
        }
    } else if clean.eq_ignore_ascii_case("worktreeconfig") {
        *enabled = true;
    }
}

/// Returns `true` when a gitconfig sets `[extensions] worktreeConfig = true`
/// (handling UTF-8 BOM, bare boolean keys, and inline section entries, `MR2-S-15`).
fn config_enables_worktree_config(text: &str) -> bool {
    let body = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut in_ext = false;
    let mut enabled = false;
    for raw_line in body.lines() {
        let trimmed = raw_line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(after_open) = trimmed.strip_prefix('[') {
            if let Some(close_idx) = after_open.find(']') {
                let header = &after_open[..close_idx];
                in_ext = header.trim().eq_ignore_ascii_case("extensions");
                let rest = &after_open[close_idx + 1..];
                if in_ext && !rest.trim().is_empty() {
                    parse_extensions_worktree_entry(rest, &mut enabled);
                }
            } else {
                in_ext = false;
            }
            continue;
        }
        if in_ext {
            parse_extensions_worktree_entry(trimmed, &mut enabled);
        }
    }
    enabled
}

fn read_small_regular_file_capped(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if is_symlink_or_reparse(&meta) || !meta.file_type().is_file() || meta.len() > max_bytes {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    if file.take(max_bytes + 1).read_to_end(&mut buf).is_err() || buf.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn read_small_regular_file(path: &Path) -> Option<String> {
    read_small_regular_file_capped(path, MAX_GITCONFIG_BYTES)
}

fn is_safe_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !is_symlink_or_reparse(&m) && m.is_dir())
}

/// Resolve the repo's local git config path(s) from `cwd`, handling standard
/// `.git/config`, main-worktree `.git/config.worktree` when
/// `extensions.worktreeConfig = true`, and linked worktree / submodule `.git`
/// files (`gitdir:` + `commondir`) with UTF-8-safe parsing and symlink/reparse
/// plus size guards (`MR2-S-8`, `MR2-S-15`).
fn local_git_config_paths(cwd: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(root) = cwd
        .ancestors()
        .find(|d| std::fs::symlink_metadata(d.join(".git")).is_ok())
    else {
        return out;
    };
    let dot_git = root.join(".git");
    let Ok(meta) = std::fs::symlink_metadata(&dot_git) else {
        return out;
    };
    if is_symlink_or_reparse(&meta) {
        return out;
    }
    if meta.is_dir() {
        let cfg_path = dot_git.join("config");
        if let Some(cfg_text) = read_small_regular_file(&cfg_path) {
            if config_enables_worktree_config(&cfg_text) {
                out.push(dot_git.join("config.worktree"));
            }
        }
        out.push(cfg_path);
        return out;
    }
    if !meta.file_type().is_file() {
        return out;
    }
    let Some(text) = read_small_regular_file_capped(&dot_git, MAX_POINTER_FILE_BYTES) else {
        return out;
    };
    let body = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let Some(raw_gd) = body.lines().find_map(|l| {
        let t = l.trim();
        t.get(..7)
            .filter(|p| p.eq_ignore_ascii_case("gitdir:"))
            .map(|_| t[7..].trim())
    }) else {
        return out;
    };
    if raw_gd.is_empty() || raw_gd.contains('\0') {
        return out;
    }
    let gd_path = Path::new(raw_gd);
    let gitdir = if gd_path.is_absolute() {
        gd_path.to_path_buf()
    } else {
        root.join(gd_path)
    };
    if !is_safe_dir(&gitdir) {
        return out;
    }
    out.push(gitdir.join("config.worktree"));
    let commondir_file = gitdir.join("commondir");
    if let Some(cd_raw) = read_small_regular_file_capped(&commondir_file, MAX_POINTER_FILE_BYTES) {
        let trimmed = cd_raw.trim();
        if !trimmed.is_empty() && !trimmed.contains('\0') {
            let cd = Path::new(trimmed);
            let common = if cd.is_absolute() {
                cd.to_path_buf()
            } else {
                gitdir.join(cd)
            };
            if is_safe_dir(&common) {
                out.push(common.join("config"));
            }
        }
    }
    out.push(gitdir.join("config"));
    out
}

/// Returns `true` when the repo at/above `cwd` explicitly sets `[core] autocrlf`
/// in its local git config (so local overrides like `core.autocrlf=false` win).
pub fn local_git_sets_autocrlf(cwd: &Path) -> bool {
    for cfg_path in local_git_config_paths(cwd) {
        if let Some(text) = read_small_regular_file(&cfg_path) {
            if parse_core_autocrlf(&text).is_some() {
                return true;
            }
        }
    }
    false
}

/// Walk up from trusted `git.exe` (refusing symlinks/reparse points) to locate
/// `<GitInstallDir>/etc/gitconfig` on Windows.
#[cfg(windows)]
fn find_trusted_windows_system_gitconfig() -> Option<PathBuf> {
    let git_exe = find_trusted_git()?;
    let mut dir = git_exe.parent()?;
    for _ in 0..3 {
        let etc_dir = dir.join("etc");
        if is_safe_dir(&etc_dir) {
            let cand = etc_dir.join("gitconfig");
            if std::fs::symlink_metadata(&cand)
                .is_ok_and(|m| !is_symlink_or_reparse(&m) && m.file_type().is_file())
            {
                return Some(cand);
            }
        }
        dir = match dir.parent() {
            Some(p) => p,
            None => break,
        };
    }
    None
}

/// Pure-Rust lookup of safe `core.autocrlf` from `sys_gitconfig` when the repo
/// at `cwd` does not locally override `core.autocrlf` (`C2-E2E-1`).
pub fn resolve_system_autocrlf_with(
    cwd: &Path,
    sys_gitconfig: Option<&Path>,
) -> Option<&'static str> {
    if local_git_sets_autocrlf(cwd) {
        return None;
    }
    let text = read_small_regular_file(sys_gitconfig?)?;
    parse_core_autocrlf(&text)
}

/// On Windows, preserve safe non-executable `core.autocrlf` from trusted
/// `<GitRoot>/etc/gitconfig` when `GIT_CONFIG_NOSYSTEM=1` is set and the local
/// repo config does not explicitly override `core.autocrlf` (`C2-E2E-1`).
pub fn windows_system_autocrlf_for(cwd: &Path) -> Option<&'static str> {
    #[cfg(windows)]
    {
        let sys = find_trusted_windows_system_gitconfig();
        resolve_system_autocrlf_with(cwd, sys.as_deref())
    }
    #[cfg(not(windows))]
    {
        let _ = cwd;
        None
    }
}
