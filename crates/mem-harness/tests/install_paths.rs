//! `mem-harness install` prints the path of the running binary. Run from an
//! npm layout it must print the platform package's native binary (so no
//! Node runs in a hook), and it must warn when that binary sits in a package
//! runner's cache such as npx's, whose paths do not survive.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A fresh folder for one test, built per component so it holds on Windows.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mh-install-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Copy the built binary to `dir/<parts...>/mem-harness[.exe]` and run
/// `install` there.
fn install_from(dir: &Path, parts: &[&str]) -> (String, String) {
    let mut at = dir.to_path_buf();
    for p in parts {
        at.push(p);
    }
    std::fs::create_dir_all(&at).unwrap();
    let exe = at.join(format!("mem-harness{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(env!("CARGO_BIN_EXE_mem-harness"), &exe).unwrap();
    let out = Command::new(&exe).arg("install").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn mcp_line(stdout: &str) -> &str {
    stdout
        .lines()
        .find(|l| l.starts_with("claude mcp add"))
        .expect("an mcp add line")
}

#[test]
fn global_npm_install_prints_the_native_binary_without_a_warning() {
    let dir = scratch("global");
    let plat = "mem-harness-test-plat";
    let (stdout, stderr) = install_from(
        &dir,
        &[
            "lib",
            "node_modules",
            "@iron_adamant",
            "mem-harness",
            "node_modules",
            "@iron_adamant",
            plat,
        ],
    );
    let line = mcp_line(&stdout);
    assert!(line.ends_with(" mcp"), "{line}");
    // The native binary in the platform package, not the Node launcher.
    assert!(line.contains(plat), "{line}");
    assert!(!line.contains("node "), "{line}");
    assert!(!line.contains(".js"), "{line}");
    assert!(!stderr.contains("warning"), "{stderr}");
    // Every hook runs the same native binary.
    assert_eq!(stdout.matches(plat).count(), 1 + 9, "{stdout}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn npx_cache_install_warns_and_names_the_lasting_fix() {
    let dir = scratch("npx");
    let (stdout, stderr) = install_from(
        &dir,
        &[
            "_npx",
            "5f2a9c",
            "node_modules",
            "@iron_adamant",
            "mem-harness-test-plat",
        ],
    );
    assert!(stderr.contains("package runner's cache"), "{stderr}");
    assert!(
        stderr.contains("npm install -g @iron_adamant/mem-harness"),
        "{stderr}"
    );
    // It still prints the settings, so a deliberate npx user can go on.
    assert!(mcp_line(&stdout).contains("_npx"));
    std::fs::remove_dir_all(&dir).ok();
}
