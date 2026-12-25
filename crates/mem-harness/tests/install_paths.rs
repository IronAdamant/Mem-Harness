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
    // Every hook runs the same native binary, and Claude PreToolUse covers dispatch tools.
    assert_eq!(stdout.matches(plat).count(), 1 + 9, "{stdout}");
    assert!(
        stdout.contains("Write|Edit|MultiEdit|NotebookEdit|Bash|Agent|Task|SendMessage|mcp__mem-harness__harness_measure|mcp__mem-harness__harness_call"),
        "install --host claude PreToolUse matcher must include shell, dispatch, and measure tools: {stdout}"
    );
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

#[test]
fn doctor_json_fails_closed_when_shadow_copy_is_planted() {
    let dir = scratch("doctor-shadow");
    let cfg_path = dir.join("minimal-harness.json");
    std::fs::write(&cfg_path, r#"{"version":1,"backends":[]}"#).unwrap();

    // Clean repo -> ok: true, exit 0, shadow-copy-check PASS.
    let clean = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["doctor", "--json"])
        .current_dir(&dir)
        .env("MEM_HARNESS_CONFIG", &cfg_path)
        .env("MEM_HARNESS_PROJECT", &dir)
        .output()
        .unwrap();
    assert!(
        clean.status.success(),
        "clean doctor --json must exit 0: {:?}",
        String::from_utf8_lossy(&clean.stdout)
    );
    let clean_json = mh_json::parse(String::from_utf8_lossy(&clean.stdout).trim()).unwrap();
    assert_eq!(
        clean_json.get("ok").and_then(mh_json::Value::as_bool),
        Some(true),
        "{clean_json:?}"
    );

    // Plant workspace-local .gemini/hooks.json shadow copy -> ok: false, non-zero exit, shadow-copy-check FAIL.
    std::fs::create_dir_all(dir.join(".gemini")).unwrap();
    std::fs::write(
        dir.join(".gemini/hooks.json"),
        r#"{"mem-harness":{"SessionStart":[{"type":"command","command":"mem-harness hook --host agy session-start"}]}}"#,
    )
    .unwrap();
    let bad = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["doctor", "--json"])
        .current_dir(&dir)
        .env("MEM_HARNESS_CONFIG", &cfg_path)
        .env("MEM_HARNESS_PROJECT", &dir)
        .output()
        .unwrap();
    assert!(
        !bad.status.success(),
        "doctor --json with planted shadow copy must exit non-zero: {:?}",
        String::from_utf8_lossy(&bad.stdout)
    );
    let bad_json = mh_json::parse(String::from_utf8_lossy(&bad.stdout).trim()).unwrap();
    assert_eq!(
        bad_json.get("ok").and_then(mh_json::Value::as_bool),
        Some(false),
        "{bad_json:?}"
    );
    let ledger = bad_json
        .get("tool_ledger")
        .and_then(mh_json::Value::as_array)
        .unwrap();
    let shadow_status = ledger
        .iter()
        .find(|e| e.get("tool").and_then(mh_json::Value::as_str) == Some("shadow-copy-check"))
        .and_then(|e| e.get("status"))
        .and_then(mh_json::Value::as_str);
    assert_eq!(shadow_status, Some("FAIL"), "{bad_json:?}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn hook_help_exits_immediately_without_reading_stdin() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["hook", "--help"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Hold stdin open so a buggy `hook --help` that reads stdin would hang.
    let _held_stdin = child.stdin.take();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "mem-harness hook --help blocked waiting for stdin"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert!(status.success(), "hook --help exited {status}");
    let mut out = String::new();
    use std::io::Read;
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(out.contains("Usage: mem-harness hook"), "{out}");
}

#[test]
fn brief_repo_markdown_exports_under_1000_tokens_and_refuses_home() {
    let dir = scratch("brief-md");
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::create_dir_all(dir.join(".swarmnotes")).unwrap();
    std::fs::write(
        dir.join(".swarmnotes/r-1.md"),
        "---\nkind: constraint\nsummary: Keep zero external deps.\nstatus: active\n---\nBody\n",
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["brief", "--repo", &dir.to_string_lossy(), "--markdown"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "brief --repo --markdown failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let md = String::from_utf8(out.stdout).unwrap();
    assert!(md.contains("# Portable Engineering Brief"), "{md}");
    assert!(md.contains("Keep zero external deps."), "{md}");
    assert!(
        md.len() <= mh_hooks::portable_brief::PORTABLE_MARKDOWN_MAX_CHARS,
        "portable markdown brief exceeded <1,000-token cap: {} bytes",
        md.len()
    );

    // Refuses $HOME unless --allow-home-root is passed.
    let home_refused = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["brief", "--repo", r"C:\Users\alice", "--markdown"])
        .output()
        .unwrap();
    assert!(
        !home_refused.status.success(),
        "brief --repo $HOME must fail closed"
    );
    let stderr = String::from_utf8_lossy(&home_refused.stderr);
    assert!(stderr.to_ascii_lowercase().contains("home"), "{stderr}");

    std::fs::remove_dir_all(&dir).ok();
}
