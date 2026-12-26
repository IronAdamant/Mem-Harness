//! Strict project-root validation extensions (`C1-RT-6`, `C1-CB-2`, `C1-RT-14`):
//! - Rejects Windows drive-relative paths (`C:foo`, `C:`)
//! - Rejects nonexistent directories (`Z:\nope`)
//! - Rejects OS system directories (`%SystemRoot%`/`C:\Windows`, `/etc`, `/usr`,
//!   `/System`, etc.) both lexically AND after canonicalizing NTFS junctions and
//!   relative traversals (`../../../../../../../../Windows`)
//! - Parses operator-configured workspace roots (`MEM_HARNESS_WORKSPACE_ROOTS`)

use std::path::{Path, PathBuf};

/// Returns `true` when `raw` is a Windows drive-relative path such as `C:foo`
/// or `C:` (drive letter + colon NOT followed by `\` or `/`).
pub fn is_windows_drive_relative(raw: &str) -> bool {
    let s = raw.trim();
    let b = s.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && !matches!(b.get(2), Some(b'\\' | b'/'))
}

fn normalize_slash_lower(p: &Path) -> String {
    let s = crate::project::plain(p.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/");
    let stripped = s
        .strip_prefix("//?/")
        .or_else(|| s.strip_prefix("//./"))
        .unwrap_or(&s);
    stripped.trim_end_matches('/').to_ascii_lowercase()
}

fn matches_dir_or_child(norm_lower: &str, blocked_lower: &str) -> bool {
    norm_lower == blocked_lower || norm_lower.starts_with(&format!("{blocked_lower}/"))
}

fn is_os_system_norm(norm_lower: &str) -> bool {
    if norm_lower.is_empty() {
        return false;
    }
    // Windows system roots (e.g. `c:/windows`, `c:/windows/...`, `%SystemRoot%`).
    let b = norm_lower.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_lowercase() && b[1] == b':' && b[2] == b'/' {
        let rest = &norm_lower[3..];
        if rest == "windows"
            || rest.starts_with("windows/")
            || rest == "program files"
            || rest.starts_with("program files/")
            || rest == "program files (x86)"
            || rest.starts_with("program files (x86)/")
            || rest == "programdata"
            || rest.starts_with("programdata/")
            || rest == "system volume information"
            || rest.starts_with("system volume information/")
        {
            return true;
        }
    }
    // Dynamic `%SystemRoot%` / `%WINDIR%` (in case Windows is installed elsewhere).
    for var in ["SystemRoot", "SYSTEMROOT", "WINDIR"] {
        if let Ok(val) = std::env::var(var) {
            let v = val.trim();
            if !v.is_empty() {
                let blocked = normalize_slash_lower(Path::new(v));
                if !blocked.is_empty() && matches_dir_or_child(norm_lower, &blocked) {
                    return true;
                }
            }
        }
    }
    // Unix / macOS OS system directories (never blocking `/tmp` or `/var/folders`).
    let unix_norm = norm_lower
        .strip_prefix("/system/volumes/data")
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(norm_lower);
    const UNIX_SYS_DIRS: &[&str] = &[
        "/etc",
        "/private/etc",
        "/usr",
        "/system",
        "/library",
        "/applications",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
    ];
    const UNIX_EXACT_DIRS: &[&str] = &[
        "/users",
        "/home",
        "/volumes",
        "/private",
        "/var",
        "/private/var",
        "/var/root",
        "/private/var/root",
    ];
    UNIX_EXACT_DIRS.contains(&unix_norm)
        || UNIX_SYS_DIRS
            .iter()
            .any(|d| matches_dir_or_child(unix_norm, d))
}

/// Lexically collapse `.` and `..` components so relative traversals like
/// `../../../../../../../../Windows` are caught even before/without disk access.
fn lexical_resolve(path: &Path) -> PathBuf {
    use std::path::Component;
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    out
}

/// Returns `true` if `path` names an OS system directory (e.g. `C:\Windows`,
/// `%SystemRoot%`, `/etc`, `/usr`, `/System`) lexically OR after canonicalizing
/// NTFS junctions, symlinks, and relative traversals.
pub fn is_os_system_dir(path: &Path) -> bool {
    if is_os_system_norm(&normalize_slash_lower(path)) {
        return true;
    }
    let lex = lexical_resolve(path);
    if is_os_system_norm(&normalize_slash_lower(&lex)) {
        return true;
    }
    if let Ok(canon) = crate::project::canonical(path) {
        if is_os_system_norm(&normalize_slash_lower(&canon)) {
            return true;
        }
    }
    false
}

/// Operator-configured additional allowed workspace roots from
/// `MEM_HARNESS_WORKSPACE_ROOTS` (PATH-style delimiter: `;` on Windows, `:` on Unix).
pub fn allowed_workspace_roots() -> Vec<PathBuf> {
    let Some(raw) = std::env::var_os("MEM_HARNESS_WORKSPACE_ROOTS") else {
        return Vec::new();
    };
    std::env::split_paths(&raw)
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(|p| crate::project::canonical(&p).unwrap_or(p))
        .collect()
}

/// True when `target` is equal to or strictly inside `base` (canonicalized,
/// case-insensitive on Windows/macOS).
pub fn is_same_or_within(target: &Path, base: &Path) -> bool {
    let t = crate::project::canonical(target).unwrap_or_else(|_| target.to_path_buf());
    let b = crate::project::canonical(base).unwrap_or_else(|_| base.to_path_buf());
    let ts = normalize_slash_lower(&t);
    let bs = normalize_slash_lower(&b);
    if cfg!(any(windows, target_os = "macos")) {
        !bs.is_empty() && (ts == bs || ts.starts_with(&format!("{bs}/")))
    } else {
        let t_raw = t.to_string_lossy().trim_end_matches('/').to_string();
        let b_raw = b.to_string_lossy().trim_end_matches('/').to_string();
        !b_raw.is_empty() && (t_raw == b_raw || t_raw.starts_with(&format!("{b_raw}/")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_drive_relative_and_os_system_dirs() {
        assert!(is_windows_drive_relative("C:foo"));
        assert!(is_windows_drive_relative("C:foo\\bar"));
        assert!(is_windows_drive_relative("c:"));
        assert!(!is_windows_drive_relative(r"C:\foo"));
        assert!(!is_windows_drive_relative("C:/foo"));
        assert!(!is_windows_drive_relative("relative/path"));

        assert!(is_os_system_dir(Path::new(r"C:\Windows")));
        assert!(is_os_system_dir(Path::new(r"C:\Windows\System32")));
        assert!(is_os_system_dir(Path::new("/etc")));
        assert!(is_os_system_dir(Path::new("/etc/ssh")));
        assert!(is_os_system_dir(Path::new("/usr/bin")));
        assert!(is_os_system_dir(Path::new("/System/Library")));
        assert!(!is_os_system_dir(&std::env::temp_dir()));
    }
}
