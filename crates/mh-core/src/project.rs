//! Project root discovery and command lookup.

use crate::velum::root::{self as vroot, RootError};
use std::path::{Path, PathBuf};

/// Explicit opt-in override allowing `$HOME` or a filesystem root as a project root.
pub fn allow_home_root_env() -> bool {
    std::env::var("MEM_HARNESS_ALLOW_HOME_ROOT")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

/// Returns `true` when `path` is a user home directory (`$HOME` / `USERPROFILE` /
/// `C:\Users\*` / `/Users/*` / `/home/*` / `/root`), a filesystem root (`/`, `C:\`),
/// or an OS system directory (`%SystemRoot%`/`C:\Windows`, `/etc`, `/usr`, `/System`).
pub fn is_refused_root(path: &Path) -> bool {
    vroot::is_filesystem_root(path)
        || vroot::is_home_dir(path)
        || crate::root_guard::is_os_system_dir(path)
}

/// Returns `true` when `dir` directly holds a `.git` folder or worktree gitfile.
pub fn has_git_marker(dir: &Path) -> bool {
    vroot::has_git_marker(dir)
}

/// Dynamically resolve and validate a candidate project root.
///
/// - Unconditionally rejects Windows drive-relative paths (`C:foo`), device paths,
///   NTFS ADS, nonexistent directories (`Z:\nope`), and OS system directories
///   (`%SystemRoot%`/`C:\Windows`, `/etc`, `/usr`, `/System`, both lexically and
///   after canonicalizing NTFS junctions and relative traversals).
/// - Hard-refuses `$HOME` and filesystem roots unless `allow_home_root == true`.
/// - Resolves the nearest enclosing `.git` directory or worktree `gitdir:` file
///   when inside a repository; falls back to the validated existing non-git
///   directory when outside git (still refusing `$HOME`, filesystem roots, and
///   OS system directories).
fn rewrite_home_hint(msg: String) -> String {
    msg.replace(
        "(pass allow_home_root: true to override)",
        "(set MEM_HARNESS_ALLOW_HOME_ROOT=1 or pass --allow-home-root)",
    )
}

pub fn validate_project_root(path: &Path, allow_home_root: bool) -> Result<PathBuf, String> {
    let raw = path.to_string_lossy();
    if crate::root_guard::is_windows_drive_relative(&raw) {
        return Err(format!(
            "refusing Windows drive-relative path '{raw}'; supply an absolute path with drive root"
        ));
    }
    if crate::root_guard::is_os_system_dir(path) {
        return Err(format!(
            "refusing OS system directory '{}' as project_root",
            path.display()
        ));
    }
    let sanitized = vroot::validate_root_path(path, allow_home_root)
        .map_err(|e| rewrite_home_hint(e.to_string()))?;
    let canon = canonical(&sanitized).map_err(|e| {
        format!(
            "project_root '{}' does not exist or is inaccessible: {e}",
            sanitized.display()
        )
    })?;
    if !canon.is_dir() {
        return Err(format!(
            "project_root '{}' is not a directory",
            canon.display()
        ));
    }
    if crate::root_guard::is_os_system_dir(&canon) {
        return Err(format!(
            "refusing OS system directory '{}' as project_root",
            canon.display()
        ));
    }
    if !allow_home_root && is_refused_root(&canon) {
        return Err(rewrite_home_hint(
            RootError::HomeDirRefused(canon).to_string(),
        ));
    }
    match vroot::discover_git_root(&canon, allow_home_root) {
        Ok(root) => {
            let resolved = canonical(&root).unwrap_or(root);
            if crate::root_guard::is_os_system_dir(&resolved) {
                return Err(format!(
                    "refusing OS system directory '{}' as project_root",
                    resolved.display()
                ));
            }
            if !allow_home_root && is_refused_root(&resolved) {
                return Err(rewrite_home_hint(
                    RootError::HomeDirRefused(resolved).to_string(),
                ));
            }
            Ok(resolved)
        }
        Err(RootError::NotGitRepo(resolved)) => {
            let clean = canonical(&resolved).unwrap_or(resolved);
            if crate::root_guard::is_os_system_dir(&clean) {
                return Err(format!(
                    "refusing OS system directory '{}' as project_root",
                    clean.display()
                ));
            }
            if !allow_home_root && is_refused_root(&clean) {
                return Err(rewrite_home_hint(
                    RootError::HomeDirRefused(clean).to_string(),
                ));
            }
            Ok(clean)
        }
        Err(e) => Err(rewrite_home_hint(e.to_string())),
    }
}

/// Multi-workspace root selector for AGY and multi-root sessions.
///
/// Picks the deepest valid git repository root across `cwd` and
/// `workspace_paths[]`, automatically skipping `$HOME` and filesystem roots
/// unless `allow_home_root == true`. Falls back to the first validated non-git
/// directory if none of the candidates is a git repository.
pub fn select_project_root<P: AsRef<Path>>(
    cwd: Option<&Path>,
    workspace_paths: &[P],
    allow_home_root: bool,
) -> Result<PathBuf, String> {
    if let Ok(root) = vroot::select_workspace_root(cwd, workspace_paths, allow_home_root) {
        return Ok(canonical(&root).unwrap_or(root));
    }
    let mut last_err: Option<String> = None;
    for cand in cwd
        .into_iter()
        .chain(workspace_paths.iter().map(AsRef::as_ref))
    {
        match validate_project_root(cand, allow_home_root) {
            Ok(p) => return Ok(p),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| "no valid project root supplied".to_string()))
}

/// The project root: `$MEM_HARNESS_PROJECT` (made absolute against
/// `start`; it must be a folder), else the nearest directory at or above
/// `start` holding `.git`, else `start`. Symlinks are resolved, so one
/// project has one root however it was reached. Hard-refuses `$HOME` and
/// filesystem roots unless `MEM_HARNESS_ALLOW_HOME_ROOT=1` is set.
pub fn root_from(start: &Path) -> Result<PathBuf, String> {
    root_from_with_override(start, allow_home_root_env())
}

/// [`root_from`] with an explicit `allow_home_root` override.
pub fn root_from_with_override(start: &Path, allow_home_root: bool) -> Result<PathBuf, String> {
    let start_canon = canonical(start).unwrap_or_else(|_| start.to_path_buf());
    if let Ok(p) = std::env::var("MEM_HARNESS_PROJECT") {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            if crate::root_guard::is_windows_drive_relative(trimmed) {
                return Err(format!(
                    "MEM_HARNESS_PROJECT refuses Windows drive-relative path '{trimmed}'"
                ));
            }
            let given = start_canon.join(trimmed);
            if crate::root_guard::is_os_system_dir(&given) {
                return Err(format!(
                    "MEM_HARNESS_PROJECT refuses OS system directory {}",
                    given.display()
                ));
            }
            return match canonical(&given) {
                Ok(c) if c.is_dir() => {
                    if crate::root_guard::is_os_system_dir(&c) {
                        return Err(format!(
                            "MEM_HARNESS_PROJECT refuses OS system directory {}",
                            c.display()
                        ));
                    }
                    if !allow_home_root && is_refused_root(&c) {
                        return Err(format!(
                            "MEM_HARNESS_PROJECT refuses home/filesystem root {}",
                            c.display()
                        ));
                    }
                    Ok(c)
                }
                Ok(c) => Err(format!(
                    "MEM_HARNESS_PROJECT {} is not a folder",
                    c.display()
                )),
                Err(e) => Err(format!("MEM_HARNESS_PROJECT {}: {e}", given.display())),
            };
        }
    }
    validate_project_root(&start_canon, allow_home_root)
}

/// The nearest directory at or above `start` holding `.git` (a folder, or
/// the file a linked worktree or submodule has). `None` outside git.
pub fn git_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|d| vroot::has_git_marker(d))
        .map(Path::to_path_buf)
}

/// Whether `MEM_HARNESS_PROJECT` is set (not empty): the session's root is
/// then that folder, not the one git discovery finds.
pub fn pinned() -> bool {
    std::env::var("MEM_HARNESS_PROJECT").is_ok_and(|p| !p.trim().is_empty())
}

/// The project a file belongs to, for checks about that file (the
/// CoordinationHub write gate), and the file's full path as resolved.
/// [`file_root_with`] with [`pinned`].
pub fn file_root(file: &Path, cwd: &Path, session: &Path) -> (PathBuf, PathBuf) {
    file_root_with(file, cwd, session, pinned())
}

/// On Windows, strip NTFS Alternate Data Stream suffixes (`:...`) and trailing
/// `.` / ASCII spaces from each normal path component using the shared
/// [`crate::config::normalize_ntfs_segment`] helper, and unwrap safe `\\?\`
/// prefixes via [`plain`]. Off Windows the path is returned unchanged.
fn sanitize_windows_path(p: &Path) -> PathBuf {
    if !cfg!(windows) {
        return p.to_path_buf();
    }
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Prefix(pre) => out.push(pre.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => out.push(".."),
            Component::Normal(os) => {
                if let Some(s) = os.to_str() {
                    let clean = crate::config::normalize_ntfs_segment(s, false);
                    if !clean.is_empty() && clean != "." {
                        out.push(clean);
                    }
                } else {
                    out.push(os);
                }
            }
        }
    }
    plain(out)
}

/// [`file_root`] with `pinned` given (tests do not touch the environment).
/// `session` is the session's project root (canonical, as [`root_from`]
/// gives it).
///
/// 1. A relative `file` is taken against `cwd` (the hook input's `cwd`;
///    `session` when that is empty).
/// 2. Its nearest existing ancestor folder is resolved (symlinks too) and
///    the rest of the path put back on, so the file need not exist yet.
///    That is the second value.
/// 3. When the session's root is pinned by `MEM_HARNESS_PROJECT` and the
///    file is inside it: the session's root. The variable names the
///    project for files in it, never for files outside it.
/// 4. Else the nearest folder at or above that ancestor holding `.git` (a
///    linked worktree is its own root, as for its own sessions).
/// 5. Else (the file is in no repository): `session`.
pub fn file_root_with(file: &Path, cwd: &Path, session: &Path, pinned: bool) -> (PathBuf, PathBuf) {
    use std::path::Component;
    let base = if cwd.as_os_str().is_empty() {
        session
    } else {
        cwd
    };
    let full = sanitize_windows_path(&base.join(file));
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    let mut found: Option<(PathBuf, bool)> = None;
    let mut at: Option<&Path> = Some(full.as_path());
    while let Some(p) = at {
        if p.is_dir() {
            if let Ok(c) = canonical(p) {
                found = Some((c, true));
                break;
            }
        } else if p.exists() {
            // Canonicalise existing files too so Windows 8.3 short names
            // (e.g. `POLICY~1.TOM`) and symlinks resolve to their real long name.
            if let Ok(c) = canonical(p) {
                found = Some((c, false));
                break;
            }
        }
        match p.components().next_back() {
            Some(Component::Normal(n)) => rest.push(n),
            Some(Component::ParentDir) => rest.push(std::ffi::OsStr::new("..")),
            _ => {}
        }
        at = p.parent();
    }
    let Some((anchor, is_dir)) = found else {
        return (session.to_path_buf(), full);
    };
    let mut path = anchor.clone();
    for c in rest.iter().rev() {
        path.push(c);
    }
    let dir = if is_dir {
        anchor
    } else {
        anchor.parent().unwrap_or(&anchor).to_path_buf()
    };
    if pinned && dir.starts_with(session) {
        return (session.to_path_buf(), path);
    }
    let root = git_root(&dir).unwrap_or_else(|| session.to_path_buf());
    (root, path)
}

/// `canonicalize`, then on Windows [`plain`].
pub fn canonical(p: &Path) -> std::io::Result<PathBuf> {
    p.canonicalize().map(plain)
}

/// Windows: `\\?\C:\x` as `C:\x`, and `\\?\UNC\srv\share\x` as
/// `\\srv\share\x`, when the short form names the same file: shorter than
/// the 260-character limit that form has, and no `.` or `..` component or
/// name ending in a dot or space (which only the `\\?\` form keeps).
/// Anything else, and every path off Windows, is returned unchanged.
pub fn plain(p: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return p;
    }
    let Some(s) = p.to_str() else {
        return p;
    };
    let short = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' {
            rest.to_string()
        } else {
            return p;
        }
    } else {
        return p;
    };
    let odd = short
        .split('\\')
        .filter(|c| !c.is_empty())
        .skip(1)
        .any(|c| c == "." || c == ".." || c.ends_with('.') || c.ends_with(' '));
    if short.len() >= 260 || odd {
        return p;
    }
    PathBuf::from(short)
}

/// The user's home folder: on Windows `USERPROFILE` (where cargo and
/// PowerShell's `~` look), then `HOME`; elsewhere `HOME`, then
/// `USERPROFILE`. Empty values are skipped.
pub fn home() -> Option<PathBuf> {
    let (first, second) = if cfg!(windows) {
        ("USERPROFILE", "HOME")
    } else {
        ("HOME", "USERPROFILE")
    };
    std::env::var_os(first)
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os(second).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

pub fn root() -> Result<PathBuf, String> {
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot read the current folder: {e}"))?;
    root_from(&cwd)
}

pub use crate::suite_bin::{is_suite_sibling_command, is_trusted_suite_binary};

/// Find a program. A path with a folder in it (`bin/tool`, `/usr/bin/x`)
/// is taken relative to `base` (the project root), so it names the same
/// file the child is started with. `git` resolves strictly from trusted OS
/// locations, and all IronAdamant suite sibling binaries resolve FIRST from
/// `current_exe().parent()` and canonical `~/.cargo/bin` (strictly `.exe` on
/// Windows, rejecting symlinks/reparse points and never `.cmd`/`.bat` shims,
/// `C2-RT-13`). Other bare names check `PATH`, then `~/.mem-harness/bin` and
/// `~/.cargo/bin`. The result is absolute when `base` is.
pub fn find_command(cmd: &str, base: &Path) -> Option<PathBuf> {
    let p = Path::new(cmd);
    if p.components().count() == 1 && crate::git_exec::is_git_program(cmd) {
        return crate::git_exec::find_trusted_git();
    }
    if p.components().count() == 1 && is_suite_sibling_command(cmd) {
        return crate::suite_bin::find_suite_sibling(cmd);
    }
    if p.components().count() > 1 {
        let full = base.join(p);
        return candidates(&full).into_iter().find(|c| runnable(c));
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = home() {
        dirs.push(home.join(".mem-harness").join("bin"));
        dirs.push(home.join(".cargo").join("bin"));
    }
    dirs.iter()
        .filter(|d| d.is_absolute())
        .flat_map(|d| candidates(&d.join(cmd)))
        .find(|c| runnable(c))
}

/// A file the OS would start: on Unix it needs an execute bit, so a
/// non-executable file earlier on `PATH` is skipped, as `execvp` does.
fn runnable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// The files `path` may mean: on Windows `path` plus each `PATHEXT`
/// extension, but not `path` itself (Windows does not start a file with no
/// extension; it is usually a Git Bash shell script, and would fail with
/// os error 193); elsewhere just `path`.
fn candidates(path: &Path) -> Vec<PathBuf> {
    if !cfg!(windows) || path.extension().is_some() {
        return vec![path.to_path_buf()];
    }
    let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    let mut out: Vec<PathBuf> = exts
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| {
            let mut s = path.as_os_str().to_os_string();
            s.push(e.to_ascii_lowercase());
            PathBuf::from(s)
        })
        .collect();
    if !cfg!(windows) {
        out.push(path.to_path_buf());
    }
    out
}

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;
