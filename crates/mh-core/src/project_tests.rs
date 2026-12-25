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

#[test]
fn validate_project_root_rejects_nonexistent_drive_relative_and_os_system_dirs() {
    assert!(validate_project_root(Path::new(r"Z:\definitely-nonexistent-mh-root"), false).is_err());
    assert!(validate_project_root(Path::new("C:foo"), false).is_err());
    assert!(validate_project_root(Path::new("C:foo"), true).is_err());
    assert!(validate_project_root(Path::new(r"C:\Windows"), false).is_err());
    assert!(validate_project_root(Path::new(r"C:\Windows"), true).is_err());
    assert!(validate_project_root(Path::new("/etc"), false).is_err());
    assert!(validate_project_root(Path::new("/usr"), false).is_err());
    assert!(validate_project_root(Path::new("/System"), false).is_err());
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
    let (root, path) = file_root_with(&b.join("src/old/new.rs"), &a, &a, false);
    assert_eq!(root, b);
    assert_eq!(path, b.join("src/old/new.rs"));
    let (root, path) = file_root_with(&b.join("src/old/x/y/z.rs"), &a, &a, false);
    assert_eq!((root, path), (b.clone(), b.join("src/old/x/y/z.rs")));
    assert_eq!(file_root_with(&a.join("src/m.rs"), &a, &a, false).0, a);
    let (root, path) = file_root_with(Path::new("../../b/src/old/r.rs"), &a.join("src"), &a, false);
    assert_eq!((root, path), (b.clone(), b.join("src/old/r.rs")));
    let (root, path) = file_root_with(Path::new("src/old/r.rs"), &b, &a, false);
    assert_eq!((root, path), (b.clone(), b.join("src/old/r.rs")));
    let (root, _) = file_root_with(Path::new("src/q.rs"), Path::new(""), &a, false);
    assert_eq!(root, a);
    if git_root(&d).is_none() {
        let (root, path) = file_root_with(&d.join("loose/x/f.txt"), &a, &a, false);
        assert_eq!((root, path), (a.clone(), d.join("loose/x/f.txt")));
    }
    let wt = d.join("wt");
    assert_eq!(file_root_with(&wt.join("src/w.rs"), &a, &a, false).0, wt);
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_pinned_project_holds_only_its_own_files() {
    let d = repos("pinned");
    let (a, b) = (d.join("a"), d.join("b"));
    let pin = a.join("src");
    assert_eq!(file_root_with(&pin.join("x.rs"), &pin, &pin, true).0, pin);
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
