//! Integration tests for dynamic git-root selection, `$HOME`/filesystem-root
//! refusal, and `~/.mem-harness/bin/` command auto-discovery.

use mh_core::project;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn tmp(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!(
        "mh-root-guard-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    project::canonical(&d).unwrap()
}

#[test]
fn refuses_home_and_filesystem_roots_unless_explicitly_allowed() {
    assert!(project::validate_project_root(Path::new("/"), false).is_err());
    assert!(project::validate_project_root(Path::new("/Users/alice"), false).is_err());
    assert!(project::validate_project_root(Path::new("/home/bob"), false).is_err());
    assert!(project::validate_project_root(Path::new(r"C:\Users\miko5"), false).is_err());
    assert!(project::validate_project_root(Path::new(r"C:\"), false).is_err());

    if let Some(home) = project::home() {
        assert!(project::validate_project_root(&home, false).is_err());
        assert!(project::validate_project_root(&home, true).is_ok());
    }
}

#[test]
fn refuses_windows_device_paths_even_when_allow_home_root_is_true() {
    for raw in [
        r"\\?\CON",
        "//?/CON",
        r"\\.\PhysicalDrive0",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1",
        r"C:\proj\CON",
        r"C:\proj\NUL.txt",
    ] {
        let err = project::validate_project_root(Path::new(raw), true)
            .expect_err(&format!("must unconditionally reject device path {raw}"));
        assert!(
            err.to_ascii_lowercase().contains("device")
                || err.to_ascii_lowercase().contains("unsafe"),
            "{raw}: {err}"
        );
    }
}

#[test]
fn select_project_root_skips_home_and_picks_deepest_git_repo() {
    let dir = tmp("multi-ws");
    let outer = dir.join("outer");
    let inner = outer.join("nested").join("repo");
    std::fs::create_dir_all(outer.join(".git")).unwrap();
    std::fs::create_dir_all(inner.join(".git")).unwrap();
    std::fs::create_dir_all(inner.join("src")).unwrap();

    let fake_home = PathBuf::from(if cfg!(windows) {
        r"C:\Users\miko5"
    } else {
        "/home/miko5"
    });
    let chosen = project::select_project_root(
        Some(&fake_home),
        &[fake_home.clone(), outer.clone(), inner.join("src")],
        false,
    )
    .expect("must skip $HOME and pick deepest git repo");
    assert_eq!(chosen, inner);

    // When only $HOME is supplied, fail closed.
    let err =
        project::select_project_root(Some(&fake_home), std::slice::from_ref(&fake_home), false)
            .unwrap_err();
    assert!(
        err.to_ascii_lowercase().contains("home") || err.to_ascii_lowercase().contains("refus"),
        "{err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
