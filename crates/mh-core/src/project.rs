//! Project root discovery and command lookup.

use std::path::{Path, PathBuf};

/// The project root: `$MEM_HARNESS_PROJECT` (made absolute against
/// `start`; it must be a folder), else the nearest directory at or above
/// `start` holding `.git`, else `start`. Symlinks are resolved, so one
/// project has one root however it was reached. On Windows the root is in
/// its usual form (`C:\repo`), not the `\\?\C:\repo` form `canonicalize`
/// returns, which other tools and the model mishandle (see [`plain`]).
pub fn root_from(start: &Path) -> Result<PathBuf, String> {
    let start = canonical(start).unwrap_or_else(|_| start.to_path_buf());
    if let Ok(p) = std::env::var("MEM_HARNESS_PROJECT") {
        if !p.trim().is_empty() {
            let given = start.join(p.trim());
            return match canonical(&given) {
                Ok(c) if c.is_dir() => Ok(c),
                Ok(c) => Err(format!(
                    "MEM_HARNESS_PROJECT {} is not a folder",
                    c.display()
                )),
                Err(e) => Err(format!("MEM_HARNESS_PROJECT {}: {e}", given.display())),
            };
        }
    }
    Ok(git_root(&start).unwrap_or(start))
}

/// The nearest directory at or above `start` holding `.git` (a folder, or
/// the file a linked worktree or submodule has). `None` outside git.
pub fn git_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|d| d.join(".git").exists())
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

/// Find a program. A path with a folder in it (`bin/tool`, `/usr/bin/x`)
/// is taken relative to `base` (the project root), so it names the same
/// file the child is started with. A bare name is looked up in each `PATH`
/// entry, then `~/.cargo/bin` (where the suite installs), so the harness
/// works even when a host starts it with a short `PATH`. On Windows each
/// `PATHEXT` extension is tried first, so `.exe` and `.cmd` shims are found.
/// The result is absolute when `base` is.
pub fn find_command(cmd: &str, base: &Path) -> Option<PathBuf> {
    let p = Path::new(cmd);
    if p.components().count() > 1 {
        let full = base.join(p);
        return candidates(&full).into_iter().find(|c| runnable(c));
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = home() {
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
mod tests {
    use super::*;

    #[test]
    fn relative_commands_resolve_against_the_base() {
        let dir = std::env::temp_dir().join(format!("mh-core-find-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        // On Windows only a name with a PATHEXT extension is a command.
        let file = if cfg!(windows) { "tool.exe" } else { "tool" };
        std::fs::write(dir.join("bin").join(file), "x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let t = dir.join("bin").join("tool");
            std::fs::set_permissions(&t, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(dir.join("bin").join("plain"), "x").unwrap();
            assert_eq!(find_command("bin/plain", &dir), None, "not executable");
        }
        assert_eq!(
            find_command("bin/tool", &dir),
            Some(dir.join("bin").join(file))
        );
        assert_eq!(find_command("bin/none", &dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn root_is_canonical_and_git_bounded() {
        let dir = std::env::temp_dir().join(format!("mh-core-root-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        let got = root_from(&dir.join("a").join("b")).unwrap();
        assert_eq!(got, plain(dir.canonicalize().unwrap()));
        assert!(
            !got.to_string_lossy().starts_with(r"\\?\"),
            "{}",
            got.display()
        );
        assert!(same(&got, &dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `<tmp>/a` (a repository, the session's), `<tmp>/b` (another one),
    /// `<tmp>/loose` (no repository), `<tmp>/wt` (a linked worktree of a).
    fn repos(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mh-core-file-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for p in [
            "a/.git",
            "a/src",
            "b/.git",
            "b/src/old",
            "loose/x",
            "wt/src",
        ] {
            std::fs::create_dir_all(d.join(p)).unwrap();
        }
        std::fs::write(d.join("wt/.git"), "gitdir: ../a/.git/worktrees/wt\n").unwrap();
        canonical(&d).unwrap()
    }

    #[test]
    fn a_file_belongs_to_its_own_repository() {
        let d = repos("own");
        let (a, b) = (d.join("a"), d.join("b"));
        // A file in another repository: that repository, not the session's.
        let (root, path) = file_root_with(&b.join("src/old/new.rs"), &a, &a, false);
        assert_eq!(root, b);
        assert_eq!(path, b.join("src/old/new.rs"));
        // One whose folders do not exist yet still finds its repository.
        let (root, path) = file_root_with(&b.join("src/old/x/y/z.rs"), &a, &a, false);
        assert_eq!((root, path), (b.clone(), b.join("src/old/x/y/z.rs")));
        // In the session's own repository.
        assert_eq!(file_root_with(&a.join("src/m.rs"), &a, &a, false).0, a);
        // A relative path is taken against the hook's cwd.
        let (root, path) =
            file_root_with(Path::new("../../b/src/old/r.rs"), &a.join("src"), &a, false);
        assert_eq!((root, path), (b.clone(), b.join("src/old/r.rs")));
        let (root, path) = file_root_with(Path::new("src/old/r.rs"), &b, &a, false);
        assert_eq!((root, path), (b.clone(), b.join("src/old/r.rs")));
        // No cwd: the session's root.
        let (root, _) = file_root_with(Path::new("src/q.rs"), Path::new(""), &a, false);
        assert_eq!(root, a);
        // In no repository: the session's project (when the temp folder
        // itself is outside git).
        if git_root(&d).is_none() {
            let (root, path) = file_root_with(&d.join("loose/x/f.txt"), &a, &a, false);
            assert_eq!((root, path), (a.clone(), d.join("loose/x/f.txt")));
        }
        // A linked worktree is its own project.
        let wt = d.join("wt");
        assert_eq!(file_root_with(&wt.join("src/w.rs"), &a, &a, false).0, wt);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_pinned_project_holds_only_its_own_files() {
        let d = repos("pinned");
        let (a, b) = (d.join("a"), d.join("b"));
        // Pinned to `a/src`: its files are its own, though git says `a`.
        let pin = a.join("src");
        assert_eq!(file_root_with(&pin.join("x.rs"), &pin, &pin, true).0, pin);
        // Files outside it go by git.
        assert_eq!(file_root_with(&a.join("README"), &pin, &pin, true).0, a);
        assert_eq!(
            file_root_with(&b.join("src/old/y.rs"), &pin, &pin, true).0,
            b
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    fn same(a: &Path, b: &Path) -> bool {
        a.canonicalize().unwrap() == b.canonicalize().unwrap()
    }

    #[test]
    #[cfg(windows)]
    fn plain_drops_the_verbatim_prefix_only_when_safe() {
        let p = |s: &str| plain(PathBuf::from(s)).display().to_string();
        assert_eq!(p(r"\\?\C:\Users\x"), r"C:\Users\x");
        assert_eq!(p(r"\\?\UNC\srv\share\x"), r"\\srv\share\x");
        assert_eq!(p(r"C:\already"), r"C:\already");
        // Only the verbatim form can name these; keep it.
        assert_eq!(p(r"\\?\C:\a\b."), r"\\?\C:\a\b.");
        assert_eq!(p(r"\\?\C:\a\..\b"), r"\\?\C:\a\..\b");
        assert_eq!(p(r"\\?\Volume{1234}\x"), r"\\?\Volume{1234}\x");
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        assert_eq!(p(&long), long);
    }

    #[test]
    #[cfg(windows)]
    fn a_file_with_no_extension_is_not_a_windows_command() {
        let dir = std::env::temp_dir().join(format!("mh-core-noext-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin").join("shim"), "#!/bin/sh\n").unwrap();
        assert_eq!(find_command("bin/shim", &dir), None);
        std::fs::write(dir.join("bin").join("shim.cmd"), "@echo off\r\n").unwrap();
        assert_eq!(
            find_command("bin/shim", &dir),
            Some(dir.join("bin").join("shim.cmd"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn file_root_strips_windows_ntfs_trailing_dots_spaces_and_ads() {
        let d = repos("ntfs");
        let a = d.join("a");
        std::fs::create_dir_all(a.join("ci").join("gate")).unwrap();
        let expected = a.join("ci").join("gate").join("policy.toml");
        for variant in [
            "ci/gate/policy.toml.",
            "ci/gate/policy.toml ",
            "ci/gate/policy.toml. ",
            "ci/gate./policy.toml",
            "ci/gate/policy.toml::$DATA",
            "ci/gate/policy.toml:ads",
            "ci/gate/policy.toml.::$DATA",
            "ci/nonexistent./policy.toml.::$DATA",
        ] {
            let (root, path) = file_root_with(Path::new(variant), &a, &a, false);
            assert_eq!(root, a, "root mismatch for {variant}");
            let want = if variant.contains("nonexistent") {
                a.join("ci").join("nonexistent").join("policy.toml")
            } else {
                expected.clone()
            };
            assert_eq!(path, want, "path mismatch for {variant}");
        }
        let abs_ads = format!(
            "{}\\CI\\GATE\\POLICY.TOML.::$DATA",
            a.to_string_lossy().to_uppercase()
        );
        let (root, path) = file_root_with(Path::new(&abs_ads), &a, &a, false);
        assert_eq!(root, a);
        assert_eq!(
            path.to_string_lossy().to_lowercase(),
            expected.to_string_lossy().to_lowercase()
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
