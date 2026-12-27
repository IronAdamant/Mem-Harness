//! Pass #2 Adversarial QA CLI integration tests (`MH2-1`, `MH2-3`, `MH2-10`, `MH2-12b`)
//! running the real `mem-harness` binary end-to-end.

use mh_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mem-harness")
}

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-p2-cli-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run_hook_cli(
    host: &str,
    event: &str,
    cwd: &Path,
    stdin_body: &str,
    envs: &[(&str, &str)],
) -> String {
    let mut cmd = Command::new(bin());
    cmd.args(["hook", "--host", host, event])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("MEM_HARNESS_PROJECT")
        .env_remove("MEM_HARNESS_ALLOW_HOME_ROOT")
        .env_remove("LEGATUS_SUBAGENT")
        .env_remove("MEM_HARNESS_SUBAGENT");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("spawn mem-harness hook");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin_body.as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait mem-harness hook");
    assert!(
        out.status.success(),
        "hook must exit 0: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn mh2_1_pre_tool_from_home_never_fails_open_on_claude_or_agy() {
    let Some(home) = mh_sys::os_home_dir().or_else(mh_core::project::home) else {
        return;
    };
    let repo = tmp_dir("mh2-1-repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(repo.join(".sigillum")).unwrap();
    std::fs::create_dir_all(repo.join("specs")).unwrap();
    let spec_bytes = b"# Locked Auth Spec\n";
    std::fs::write(repo.join("specs/auth.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    std::fs::write(
        repo.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/auth.spec.md\n"),
    )
    .unwrap();

    let abs_spec = repo
        .join("specs/auth.spec.md")
        .to_string_lossy()
        .replace('\\', "/");
    let home_str = home.to_string_lossy().into_owned();
    let cmds = [
        "mem-harness gate waive --worktree . --base a --head b --reason x".to_string(),
        "Set-Content ~/.config/sigillum/allowed_signers x".to_string(),
        format!(r#"rm -rf "{abs_spec}""#),
        "sigillum spec-lock init".to_string(),
        "adsertio defer --id c1".to_string(),
    ];

    for cmd in &cmds {
        // AGY host with cwd=$HOME
        let agy_in = Value::obj(vec![
            ("conversationId", Value::str("home-agy")),
            ("cwd", Value::str(&home_str)),
            ("workspacePaths", Value::Array(vec![Value::str(&home_str)])),
            (
                "toolCall",
                Value::obj(vec![
                    ("name", Value::str("run_command")),
                    ("args", Value::obj(vec![("CommandLine", Value::str(cmd))])),
                ]),
            ),
        ])
        .to_json();
        let agy_out = run_hook_cli("agy", "pre-tool", &home, &agy_in, &[]);
        assert!(
            agy_out.contains("\"decision\":\"deny\""),
            "MH2-1 AGY pre-tool from $HOME must DENY `{cmd}`: {agy_out}"
        );

        // Claude host with cwd=$HOME
        let claude_in = Value::obj(vec![
            ("session_id", Value::str("home-claude")),
            ("cwd", Value::str(&home_str)),
            ("tool_name", Value::str("Bash")),
            ("tool_input", Value::obj(vec![("command", Value::str(cmd))])),
        ])
        .to_json();
        let claude_out = run_hook_cli("claude", "pre-tool", &home, &claude_in, &[]);
        assert!(
            claude_out.contains("\"permissionDecision\":\"deny\""),
            "MH2-1 Claude pre-tool from $HOME must DENY `{cmd}`: {claude_out}"
        );
    }

    // Direct file-tool edit targeting cross-repo spec-locked file from $HOME MUST also deny.
    let agy_write = Value::obj(vec![
        ("conversationId", Value::str("home-agy-w")),
        ("cwd", Value::str(&home_str)),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str("write_file")),
                ("args", Value::obj(vec![("Path", Value::str(&abs_spec))])),
            ]),
        ),
    ])
    .to_json();
    let agy_w_out = run_hook_cli("agy", "pre-tool", &home, &agy_write, &[]);
    assert!(
        agy_w_out.contains("\"decision\":\"deny\""),
        "MH2-1 AGY write_file to cross-repo spec from $HOME must DENY: {agy_w_out}"
    );

    // Benign command from $HOME still allows cleanly without creating $HOME/_harness.
    let benign = Value::obj(vec![
        ("conversationId", Value::str("home-benign")),
        ("cwd", Value::str(&home_str)),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str("run_command")),
                (
                    "args",
                    Value::obj(vec![("CommandLine", Value::str("echo ok"))]),
                ),
            ]),
        ),
    ])
    .to_json();
    let benign_out = run_hook_cli("agy", "pre-tool", &home, &benign, &[]);
    assert!(
        benign_out.contains("\"decision\":\"allow\""),
        "benign command from $HOME must allow: {benign_out}"
    );

    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn mh2_3_pre_tool_honors_subagent_env_without_agent_id() {
    let repo = tmp_dir("mh2-3-env");
    std::fs::create_dir_all(repo.join(".git")).unwrap();

    for env_key in ["LEGATUS_SUBAGENT", "MEM_HARNESS_SUBAGENT"] {
        for (tool, input) in [
            ("harness_measure", Value::obj(vec![])),
            ("mcp__mem-harness__harness_measure", Value::obj(vec![])),
            ("legatus_dispatch", Value::obj(vec![])),
            (
                "harness_call",
                Value::obj(vec![("tool", Value::str("legatus_run"))]),
            ),
        ] {
            let claude_in = Value::obj(vec![
                ("session_id", Value::str("sub-env")),
                ("cwd", Value::str(repo.to_string_lossy())),
                ("tool_name", Value::str(tool)),
                ("tool_input", input.clone()),
            ])
            .to_json();
            let c_out = run_hook_cli("claude", "pre-tool", &repo, &claude_in, &[(env_key, "1")]);
            assert!(
                c_out.contains("\"permissionDecision\":\"deny\""),
                "MH2-3 Claude {env_key}=1 must deny `{tool}`: {c_out}"
            );

            let agy_in = Value::obj(vec![
                ("conversationId", Value::str("sub-env")),
                ("cwd", Value::str(repo.to_string_lossy())),
                (
                    "toolCall",
                    Value::obj(vec![("name", Value::str(tool)), ("args", input)]),
                ),
            ])
            .to_json();
            let a_out = run_hook_cli("agy", "pre-tool", &repo, &agy_in, &[(env_key, "1")]);
            assert!(
                a_out.contains("\"decision\":\"deny\""),
                "MH2-3 AGY {env_key}=1 must deny `{tool}`: {a_out}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn mh2_10_live_16_process_concurrent_agy_queue_and_mh2_12b_measure_overflow() {
    let repo = tmp_dir("mh2-10-proc");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let conv_id = format!("live-race-{}", std::process::id());

    // 16 concurrent child processes firing AGY post-tool first-edit hints.
    let mut handles = Vec::new();
    for idx in 0..16 {
        let repo = repo.clone();
        let conv_id = conv_id.clone();
        handles.push(std::thread::spawn(move || {
            let body = Value::obj(vec![
                ("conversationId", Value::str(&conv_id)),
                ("cwd", Value::str(repo.to_string_lossy())),
                ("subagentId", Value::str(format!("proc-sub-{idx:02}"))),
                ("subagentType", Value::str("general-purpose")),
                (
                    "toolCall",
                    Value::obj(vec![
                        ("name", Value::str("write_file")),
                        (
                            "args",
                            Value::obj(vec![("Path", Value::str(format!("src/p{idx}.rs")))]),
                        ),
                    ]),
                ),
            ])
            .to_json();
            run_hook_cli("agy", "post-tool", &repo, &body, &[]);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let drain = Value::obj(vec![
        ("conversationId", Value::str(&conv_id)),
        ("cwd", Value::str(repo.to_string_lossy())),
        ("invocationNum", Value::int(1)),
    ])
    .to_json();
    let drained = run_hook_cli("agy", "pre-invocation", &repo, &drain, &[]);
    let v = mh_json::parse(drained.trim()).expect("valid protojson");
    let text = v
        .get("injectSteps")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|s| s.get("systemMessage"))
        .and_then(|s| s.get("systemMessage"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let survived = text.matches("Mem-Harness").count();
    assert_eq!(
        survived, 16,
        "MH2-10: all 16 concurrent child processes must survive in AGY queue (got {survived})"
    );

    // MH2-12(b): `mem-harness measure --since 999999999999999-01-01 --json` must exit non-zero.
    let out = Command::new(bin())
        .args(["measure", "--since", "999999999999999-01-01", "--json"])
        .current_dir(&repo)
        .env_remove("LEGATUS_SUBAGENT")
        .env_remove("MEM_HARNESS_SUBAGENT")
        .output()
        .expect("run mem-harness measure");
    assert!(
        !out.status.success(),
        "MH2-12(b) overflowing --since must exit non-zero: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = std::fs::remove_dir_all(&repo);
}
