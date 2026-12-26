//! Trusted resolution for IronAdamant suite sibling binaries (`C2-RT-13`).
//!
//! Resolves ALL suite sibling binaries FIRST from `current_exe().parent()` and
//! canonical `~/.cargo/bin` (strictly `.exe` on Windows, rejecting symlinks and
//! NTFS reparse points, and NEVER executing `.cmd`/`.bat` shims from untrusted
//! caller `PATH`) before any fallback.

use crate::project::{canonical, home};
use std::path::{Path, PathBuf};

/// Returns `true` when bare command `cmd` names an IronAdamant suite sibling
/// binary that MUST be resolved from `current_exe().parent()` / canonical
/// `~/.cargo/bin` (strictly `.exe` on Windows, never `.cmd`/`.bat` shims from
/// untrusted caller `PATH`, `C2-RT-13`).
pub fn is_suite_sibling_command(cmd: &str) -> bool {
    let p = Path::new(cmd);
    if p.components().count() != 1 {
        return false;
    }
    let low = cmd.trim().to_ascii_lowercase();
    let stem = low
        .strip_suffix(".exe")
        .or_else(|| low.strip_suffix(".cmd"))
        .or_else(|| low.strip_suffix(".bat"))
        .or_else(|| low.strip_suffix(".com"))
        .unwrap_or(&low);
    const EXACT: &[&str] = &[
        "wikifier",
        "probatio",
        "coordinationhub",
        "swarmnotes",
        "velum",
        "mem-harness",
    ];
    if EXACT.contains(&stem) {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "stele-context",
        "wikifier",
        "chisel",
        "trammel",
        "probatio",
        "coordinationhub",
        "relatum",
        "libellus",
        "adsertio",
        "sigillum",
        "vigil",
        "mnema",
        "atlas",
        "praxis",
        "certum",
        "limes",
        "bilanx",
        "fabrica",
        "legatus",
    ];
    PREFIXES.iter().any(|pfx| {
        stem == *pfx
            || stem
                .strip_prefix(pfx)
                .is_some_and(|r| r.starts_with('-') || r.starts_with('_'))
    })
}

fn is_trusted_suite_dir(dir: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        std::fs::symlink_metadata(dir)
            .is_ok_and(|m| m.is_dir() && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Reject world-writable directories (`o+w`) while permitting macOS
        // Homebrew/admin `0o775` directories (`/opt/homebrew/bin`, `/usr/local/bin`).
        std::fs::metadata(dir).is_ok_and(|m| m.is_dir() && (m.mode() & 0o002) == 0)
    }
    #[cfg(not(any(windows, unix)))]
    {
        dir.is_dir()
    }
}

/// Verify a candidate suite sibling binary is a trusted executable:
/// - Windows: regular `.exe` file, non-symlink/non-reparse, never `.cmd`/`.bat`/`.com`.
/// - Unix: regular executable file (following Homebrew/Nix/Stow symlinks safely),
///   not world-writable (`o+w`), with target and parent dir outside CWD when symlinked.
pub fn is_trusted_suite_binary(p: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        let is_exe = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            return false;
        }
        std::fs::symlink_metadata(p)
            .is_ok_and(|m| m.is_file() && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let cwd_canon = std::env::current_dir()
            .ok()
            .and_then(|d| std::fs::canonicalize(&d).ok());
        let mut cur = p.to_path_buf();
        let mut followed_symlink = false;
        for _ in 0..16 {
            let Some(parent) = cur.parent() else {
                return false;
            };
            if !is_trusted_suite_dir(parent) {
                return false;
            }
            if let Ok(canon_parent) = std::fs::canonicalize(parent) {
                if !is_trusted_suite_dir(&canon_parent) {
                    return false;
                }
                if followed_symlink {
                    if let Some(ref cwd) = cwd_canon {
                        if canon_parent.starts_with(cwd) {
                            return false;
                        }
                    }
                }
            }
            let Ok(lmeta) = std::fs::symlink_metadata(&cur) else {
                return false;
            };
            if lmeta.file_type().is_symlink() {
                followed_symlink = true;
                let Ok(link_target) = std::fs::read_link(&cur) else {
                    return false;
                };
                cur = if link_target.is_absolute() {
                    link_target
                } else {
                    parent.join(link_target)
                };
                continue;
            }
            if followed_symlink {
                let Ok(canon) = std::fs::canonicalize(&cur) else {
                    return false;
                };
                if let Some(ref cwd) = cwd_canon {
                    if canon.starts_with(cwd) {
                        return false;
                    }
                }
                if let Some(cp) = canon.parent() {
                    if !is_trusted_suite_dir(cp) {
                        return false;
                    }
                }
            }
            return lmeta.is_file() && (lmeta.mode() & 0o111) != 0 && (lmeta.mode() & 0o002) == 0;
        }
        false
    }
    #[cfg(not(any(windows, unix)))]
    {
        p.is_file()
    }
}

fn suite_trusted_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_dir = |d: PathBuf| {
        if !d.is_absolute() || !is_trusted_suite_dir(&d) {
            return;
        }
        let canon = canonical(&d).unwrap_or(d);
        if !dirs.iter().any(|x| x == &canon) {
            dirs.push(canon);
        }
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push_dir(parent.to_path_buf());
        }
    }
    if let Some(h) = home() {
        push_dir(h.join(".cargo").join("bin"));
        push_dir(h.join(".mem-harness").join("bin"));
    }
    #[cfg(windows)]
    {
        if let (Some(drive), Some(path)) =
            (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
        {
            let mut combined = drive;
            combined.push(path);
            let h = PathBuf::from(combined);
            push_dir(h.join(".cargo").join("bin"));
            push_dir(h.join(".mem-harness").join("bin"));
        }
    }
    dirs
}

/// Resolve a suite sibling binary FIRST from `current_exe().parent()` and
/// canonical `~/.cargo/bin` / `~/.mem-harness/bin`, falling back to `PATH`
/// strictly for trusted `.exe` binaries (rejecting symlinks/reparse points,
/// `.cmd`/`.bat` shims, and CWD).
pub fn find_suite_sibling(cmd: &str) -> Option<PathBuf> {
    let trimmed = cmd.trim();
    let bin_name = if cfg!(windows) {
        let low = trimmed.to_ascii_lowercase();
        if low.ends_with(".cmd") || low.ends_with(".bat") || low.ends_with(".com") {
            return None;
        }
        if low.ends_with(".exe") {
            trimmed.to_string()
        } else {
            format!("{trimmed}.exe")
        }
    } else {
        trimmed.to_string()
    };
    for dir in suite_trusted_dirs() {
        let cand = dir.join(&bin_name);
        if is_trusted_suite_binary(&cand) {
            return Some(cand);
        }
    }
    let cwd_canon = std::env::current_dir()
        .ok()
        .and_then(|d| canonical(&d).ok());
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            if !dir.is_absolute() || !is_trusted_suite_dir(&dir) {
                continue;
            }
            if let (Some(ref c), Ok(dc)) = (&cwd_canon, canonical(&dir)) {
                if dc.starts_with(c) {
                    continue;
                }
            }
            let cand = dir.join(&bin_name);
            if is_trusted_suite_binary(&cand) {
                return Some(cand);
            }
        }
    }
    None
}
