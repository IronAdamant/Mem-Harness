//! Trusted system `git` binary resolution and `GIT_*` environment scrubbing
//! (`C1-RT-4`, `C1-RT-5`).
//!
//! Prevents `PATH` poisoning (`git.cmd` / `git.bat` shims) and `GIT_CONFIG_COUNT`
//! / `core.fsmonitor` / `GIT_DIR` command injection across all Mem-Harness git
//! invocations and spawned backend CLIs/servers.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Platform null device for `GIT_CONFIG_GLOBAL`.
pub const fn null_device() -> &'static str {
    #[cfg(windows)]
    {
        "NUL"
    }
    #[cfg(not(windows))]
    {
        "/dev/null"
    }
}

#[cfg(windows)]
fn is_trusted_win_exe(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
}

#[cfg(windows)]
fn windows_system_drive() -> String {
    for var in ["SystemDrive", "SYSTEMDRIVE", "SystemRoot", "WINDIR"] {
        if let Ok(val) = std::env::var(var) {
            let b = val.as_bytes();
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                return format!("{}:", (b[0] as char).to_ascii_uppercase());
            }
        }
    }
    "C:".to_string()
}

/// Resolve the trusted OS `git` executable (`git.exe` on Windows, never `.cmd`
/// or `.bat` from `PATH`; root-owned system `git` on Unix).
pub fn find_trusted_git() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let drive = windows_system_drive();
        // Fixed OS install locations come FIRST (before caller-mutable ProgramFiles/PATH).
        let mut candidates: Vec<PathBuf> = vec![
            PathBuf::from(format!(r"{drive}\Program Files\Git\cmd\git.exe")),
            PathBuf::from(format!(r"{drive}\Program Files\Git\mingw64\bin\git.exe")),
            PathBuf::from(format!(r"{drive}\Program Files\Git\bin\git.exe")),
            PathBuf::from(format!(r"{drive}\Program Files (x86)\Git\cmd\git.exe")),
            PathBuf::from(format!(r"{drive}\Program Files (x86)\Git\bin\git.exe")),
        ];
        for env_pf in ["ProgramFiles", "PROGRAMFILES", "ProgramW6432"] {
            if let Ok(pf) = std::env::var(env_pf) {
                let pf = pf.trim();
                if !pf.is_empty() {
                    let base = PathBuf::from(pf);
                    candidates.push(base.join(r"Git\cmd\git.exe"));
                    candidates.push(base.join(r"Git\mingw64\bin\git.exe"));
                    candidates.push(base.join(r"Git\bin\git.exe"));
                }
            }
        }
        if let Some(found) = candidates.into_iter().find(|p| is_trusted_win_exe(p)) {
            return Some(found);
        }
        // Fallback for non-standard portable Git installs: scan PATH strictly
        // for `git.exe` (NEVER `.cmd`/`.bat`/`.com`) outside temp & CWD.
        let temp_low = std::env::temp_dir()
            .to_string_lossy()
            .to_ascii_lowercase()
            .replace('\\', "/");
        let cwd_low = std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().to_ascii_lowercase().replace('\\', "/"))
            .unwrap_or_default();
        if let Some(path_os) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_os) {
                if !dir.is_absolute() {
                    continue;
                }
                let dir_low = dir
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .replace('\\', "/");
                if (!temp_low.is_empty() && dir_low.starts_with(&temp_low))
                    || (!cwd_low.is_empty() && dir_low == cwd_low)
                {
                    continue;
                }
                let exe = dir.join("git.exe");
                if is_trusted_win_exe(&exe) {
                    return Some(exe);
                }
            }
        }
        None
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        const CANDIDATES: &[&str] = &[
            "/usr/bin/git",
            "/bin/git",
            "/usr/local/bin/git",
            "/opt/homebrew/bin/git",
            "/run/current-system/sw/bin/git",
        ];
        for cand in CANDIDATES {
            let p = Path::new(cand);
            if let Ok(m) = std::fs::metadata(p) {
                if m.is_file() && m.uid() == 0 && (m.mode() & 0o022) == 0 && (m.mode() & 0o111) != 0
                {
                    return Some(p.to_path_buf());
                }
            }
        }
        // Fallback for rootless containers / custom prefixes: non-group/world-writable executable.
        for cand in CANDIDATES {
            let p = Path::new(cand);
            if let Ok(m) = std::fs::metadata(p) {
                if m.is_file() && (m.mode() & 0o022) == 0 && (m.mode() & 0o111) != 0 {
                    return Some(p.to_path_buf());
                }
            }
        }
        if let Some(path_os) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_os) {
                if !dir.is_absolute() {
                    continue;
                }
                let p = dir.join("git");
                if let Ok(m) = std::fs::metadata(&p) {
                    if m.is_file() && (m.mode() & 0o022) == 0 && (m.mode() & 0o111) != 0 {
                        return Some(p);
                    }
                }
            }
        }
        None
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

/// Remove every `GIT_*` environment variable (case-insensitively) from `cmd`
/// and disable global/system git config files so caller `GIT_CONFIG_COUNT`,
/// `GIT_CONFIG_KEY_*`, `GIT_CONFIG_VALUE_*`, `GIT_DIR`, `GIT_WORK_TREE`,
/// `GIT_EXEC_PATH`, etc. cannot hijack git or child tools.
pub fn scrub_git_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        let upper = k.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("GIT_") {
            cmd.env_remove(&k);
        }
    }
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_EXEC_PATH",
        "GIT_TEMPLATE_DIR",
        "GIT_NAMESPACE",
        "GIT_CEILING_DIRECTORIES",
        "GIT_DISCOVERY_ACROSS_FILESYSTEM",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_REPLACE_REF_BASE",
        "GIT_EXTERNAL_DIFF",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_device())
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
}

/// Returns true when `program` refers to bare `git` (case-insensitive, with or
/// without `.exe`).
pub fn is_git_program(program: &str) -> bool {
    let p = Path::new(program);
    if p.components().count() == 1 {
        let low = program.trim().to_ascii_lowercase();
        return low == "git" || low == "git.exe";
    }
    p.file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|n| n == "git" || n == "git.exe")
}

/// Prepend hardened read-only git flags (`-c core.fsmonitor=false`) when not
/// already present in `args`.
pub fn hardened_git_args<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let has_fsmonitor = args
        .windows(2)
        .any(|w| w[0] == "-c" && w[1].eq_ignore_ascii_case("core.fsmonitor=false"));
    let mut out = Vec::with_capacity(args.len() + 2);
    if !has_fsmonitor {
        out.push("-c");
        out.push("core.fsmonitor=false");
    }
    out.extend_from_slice(args);
    out
}

#[path = "git_autocrlf.rs"]
mod git_autocrlf;
pub use git_autocrlf::{
    local_git_sets_autocrlf, parse_core_autocrlf, resolve_system_autocrlf_with,
    windows_system_autocrlf_for,
};

fn effective_git_cwd(cwd: &Path, args: &[&str]) -> PathBuf {
    let mut dir = cwd.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "-C" {
            if let Some(next) = args.get(i + 1) {
                let p = Path::new(next);
                dir = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    dir.join(p)
                };
            }
            i += 2;
            continue;
        }
        if let Some(inline) = a.strip_prefix("-C").filter(|s| !s.is_empty()) {
            let p = Path::new(inline);
            dir = if p.is_absolute() {
                p.to_path_buf()
            } else {
                dir.join(p)
            };
            i += 1;
            continue;
        }
        if matches!(a, "-c" | "--git-dir" | "--work-tree") {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    dir
}

/// Prepend hardened git flags (`-c core.fsmonitor=false` plus safe Windows
/// system `-c core.autocrlf=<val>` when local `.git/config` does not override
/// it, `C2-E2E-1`) without duplicating flags already present in `args`.
pub fn hardened_git_args_for<'a>(cwd: &Path, args: &[&'a str]) -> Vec<&'a str> {
    let has_fsmonitor = args
        .windows(2)
        .any(|w| w[0] == "-c" && w[1].eq_ignore_ascii_case("core.fsmonitor=false"));
    let has_autocrlf = args
        .windows(2)
        .any(|w| w[0] == "-c" && w[1].to_ascii_lowercase().starts_with("core.autocrlf="))
        || args
            .iter()
            .any(|a| a.to_ascii_lowercase().starts_with("-ccore.autocrlf="));
    let mut out = Vec::with_capacity(args.len() + 4);
    if !has_autocrlf {
        let repo_dir = effective_git_cwd(cwd, args);
        if let Some(val) = windows_system_autocrlf_for(&repo_dir) {
            out.push("-c");
            out.push(match val {
                "true" => "core.autocrlf=true",
                "false" => "core.autocrlf=false",
                _ => "core.autocrlf=input",
            });
        }
    }
    if !has_fsmonitor {
        out.push("-c");
        out.push("core.fsmonitor=false");
    }
    out.extend_from_slice(args);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_git_never_resolves_cmd_or_bat_shims() {
        if let Some(git) = find_trusted_git() {
            let ext = git
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            assert_ne!(
                ext,
                "cmd",
                "git must never resolve to .cmd: {}",
                git.display()
            );
            assert_ne!(
                ext,
                "bat",
                "git must never resolve to .bat: {}",
                git.display()
            );
            if cfg!(windows) {
                assert_eq!(ext, "exe", "Windows git must be .exe: {}", git.display());
            }
        }
    }

    #[test]
    fn hardened_git_args_prepends_fsmonitor_false_once() {
        let a = hardened_git_args(&["--no-optional-locks", "status"]);
        assert_eq!(
            a,
            vec![
                "-c",
                "core.fsmonitor=false",
                "--no-optional-locks",
                "status"
            ]
        );
        let b = hardened_git_args(&["-c", "core.fsmonitor=false", "status"]);
        assert_eq!(b, vec!["-c", "core.fsmonitor=false", "status"]);
    }
}
