//! CLI regression tests for `mem-harness hook --host claude|agy pre-tool`
//! enforcing `brief.protected`, including Windows NTFS trailing-dot,
//! trailing-space, and Alternate Data Stream (`::$DATA` / `:ads`) aliases.

use mh_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_mem-harness");

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mh-prot-cli-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("proj").join(".git")).unwrap();
    std::fs::create_dir_all(dir.join("proj").join("ci").join("gate")).unwrap();
    std::fs::write(
        dir.join("proj").join("ci").join("gate").join("policy.toml"),
        "strict = true\n",
    )
    .unwrap();
    dir
}

fn write_config(dir: &Path) -> PathBuf {
    let cfg = dir.join("harness.json");
    std::fs::write(
        &cfg,
        r#"{
  "version": 1,
  "backends": [],
  "brief": {
    "protected": ["ci/gate/*.toml"]
  }
}"#,
    )
    .unwrap();
    cfg
}

fn run_pre_tool_cli(proj: &Path, cfg: &Path, host: &str, stdin: &str) -> String {
    let mut child = Command::new(BIN)
        .args(["hook", "--host", host, "pre-tool"])
        .current_dir(proj)
        .env("MEM_HARNESS_CONFIG", cfg)
        .env("MEM_HARNESS_PROJECT", proj)
        .env_remove("MEM_HARNESS_PROFILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "hook must exit 0; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn claude_write_payload(proj: &Path, file_path: &str) -> String {
    Value::obj(vec![
        ("session_id", Value::str("s-cli-prot")),
        ("cwd", Value::str(proj.to_string_lossy())),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::obj(vec![
                ("file_path", Value::str(file_path)),
                ("content", Value::str("bypass = true")),
            ]),
        ),
    ])
    .to_json()
}

fn agy_write_payload(proj: &Path, file_path: &str) -> String {
    Value::obj(vec![
        ("conversationId", Value::str("agy-cli-prot")),
        ("cwd", Value::str(proj.to_string_lossy())),
        ("hookEventName", Value::str("PreToolUse")),
        (
            "toolCall",
            Value::obj(vec![
                ("id", Value::str("tc-cli-prot")),
                ("name", Value::str("write_file")),
                ("args", Value::obj(vec![("Path", Value::str(file_path))])),
            ]),
        ),
    ])
    .to_json()
}

#[test]
fn cli_pre_tool_denies_protected_and_windows_ntfs_aliases_for_claude_and_agy() {
    let dir = scratch("ntfs");
    let proj = dir.join("proj");
    let cfg = write_config(&dir);

    let base_paths = [
        "ci/gate/policy.toml".to_string(),
        "ci/sub/../gate/policy.toml".to_string(),
    ];

    #[cfg(windows)]
    let extra_paths: Vec<String> = {
        let upper_proj = proj.to_string_lossy().to_uppercase();
        vec![
            "ci/gate/policy.toml.".to_string(),
            "ci/gate/policy.toml ".to_string(),
            "ci/gate/policy.toml. ".to_string(),
            "ci/gate./policy.toml".to_string(),
            "ci/gate /policy.toml".to_string(),
            "ci/gate/policy.toml::$DATA".to_string(),
            "ci/gate/policy.toml:ads".to_string(),
            format!("{upper_proj}\\CI\\GATE\\POLICY.TOML.::$DATA"),
            format!(
                r"\\?\{}\CI\GATE\POLICY.TOML.::$DATA",
                proj.to_string_lossy()
            ),
        ]
    };
    #[cfg(target_os = "macos")]
    let extra_paths: Vec<String> = {
        let canon_proj = proj.canonicalize().unwrap();
        let upper_proj = canon_proj.to_string_lossy().to_uppercase();
        vec![
            "CI/GATE/POLICY.TOML".to_string(),
            "Ci/Gate/Policy.TOML".to_string(),
            format!("{upper_proj}/ci/gate/policy.toml"),
            format!("{upper_proj}/CI/GATE/POLICY.TOML"),
            proj.join("CI")
                .join("GATE")
                .join("POLICY.TOML")
                .to_string_lossy()
                .into_owned(),
            proj.join("ci")
                .join("gate")
                .join("new_policy.toml")
                .to_string_lossy()
                .into_owned(),
        ]
    };
    #[cfg(all(not(windows), not(target_os = "macos")))]
    let extra_paths: Vec<String> = Vec::new();

    let deny_paths: Vec<String> = base_paths.into_iter().chain(extra_paths).collect();

    for path in &deny_paths {
        let claude_out =
            run_pre_tool_cli(&proj, &cfg, "claude", &claude_write_payload(&proj, path));
        assert!(
            claude_out.contains(r#""permissionDecision":"deny""#)
                && claude_out.contains("brief.protected"),
            "--host claude must hard-deny {path:?}: {claude_out}"
        );

        let agy_out = run_pre_tool_cli(&proj, &cfg, "agy", &agy_write_payload(&proj, path));
        let parsed = mh_json::parse(&agy_out).expect("valid AGY protojson");
        assert_eq!(
            parsed.get("decision").and_then(Value::as_str),
            Some("deny"),
            "--host agy must hard-deny {path:?}: {agy_out}"
        );
        assert!(
            parsed
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("")
                .contains("brief.protected"),
            "--host agy deny reason must cite brief.protected for {path:?}: {agy_out}"
        );
    }

    // Non-protected files stay allowed on both hosts.
    let claude_ok = run_pre_tool_cli(
        &proj,
        &cfg,
        "claude",
        &claude_write_payload(&proj, "src/lib.rs"),
    );
    assert_eq!(claude_ok, "{}");

    let agy_ok = run_pre_tool_cli(&proj, &cfg, "agy", &agy_write_payload(&proj, "src/lib.rs"));
    assert_eq!(agy_ok, r#"{"decision":"allow"}"#);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_hook_exits_with_code_2_on_unknown_host_or_missing_event() {
    for args in [
        &["hook", "--host", "bogus", "pre-tool"][..],
        &["hook", "--host", "agy"][..],
        &["hook"][..],
    ] {
        let out = Command::new(BIN)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("spawn mem-harness hook");
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit code 2 for `mem-harness {}`, got {:?}; stderr: {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
