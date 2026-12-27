//! Combined Suite #2 CLI & core integration regression tests for `mem-harness`:
//! - `C2-RT-9`: `--host auto pre-tool` 1.5 MiB / 300-deep AGY payload emits AGY deny + exit 0
//! - `C2-CB-4`: CLI `pre-tool` fails closed (Claude exit 2, AGY exit 0) on swapped types & parses stringified args
//! - `C2-CB-2`: `doctor --json` returns `ok: false` (`rc=1`, `spec_lock: FAIL`) & default `brief` surfaces `Spec-Lock ERROR (damaged)`
//! - `C2-RT-13`: Suite sibling resolution rejects poisoned `PATH` `.cmd`/`.bat` shims across `find_command` & CLI
//! - `C2-E2E-1`: Pure-Rust Windows `core.autocrlf` lookup preserves local override & reads trusted system gitconfig

use mh_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_mem-harness");

fn tmp_repo(tag: &str) -> PathBuf {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("mh-c2-cli-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    dir
}

fn run_hook_cli(repo: &Path, args: &[&str], stdin_bytes: &[u8]) -> (i32, String) {
    let mut child = Command::new(BIN)
        .args(args)
        .current_dir(repo)
        .env("MEM_HARNESS_PROJECT", repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(mut sin) = child.stdin.take() {
        let _ = sin.write_all(stdin_bytes);
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

fn claude_decision(stdout: &str) -> Option<String> {
    let v = mh_json::parse(stdout.trim()).ok()?;
    v.get("hookSpecificOutput")?
        .get("permissionDecision")?
        .as_str()
        .map(str::to_string)
}

fn agy_decision(stdout: &str) -> Option<String> {
    let v = mh_json::parse(stdout.trim()).ok()?;
    v.get("decision")?.as_str().map(str::to_string)
}

#[test]
fn c2_rt9_host_auto_pre_tool_emits_agy_deny_exit_0_on_oversized_and_overdepth_agy() {
    let repo = tmp_repo("rt9");
    let big_pad = "A".repeat(1_500_000);
    let agy_big = format!(
        r#"{{"conversationId":"c-rt9","hookEventName":"PreToolUse","toolCall":{{"name":"write_file","args":{{"Path":"specs/a.md","Content":"{big_pad}"}}}}}}"#
    );
    let (code, stdout) = run_hook_cli(
        &repo,
        &["hook", "--host", "auto", "pre-tool"],
        agy_big.as_bytes(),
    );
    assert_eq!(
        code, 0,
        "AGY 1.5 MiB payload under --host auto must exit 0: {stdout}"
    );
    assert_eq!(agy_decision(&stdout).as_deref(), Some("deny"), "{stdout}");

    let deep_open = "[".repeat(300);
    let deep_close = "]".repeat(300);
    let agy_deep = format!(
        r#"{{"conversationId":"c-rt9","hookEventName":"PreToolUse","toolCall":{{"name":"write_file","args":{{"x":{deep_open}1{deep_close}}}}}}}"#
    );
    let (code_d, stdout_d) = run_hook_cli(
        &repo,
        &["hook", "--host", "auto", "pre-tool"],
        agy_deep.as_bytes(),
    );
    assert_eq!(
        code_d, 0,
        "AGY 300-deep payload under --host auto must exit 0: {stdout_d}"
    );
    assert_eq!(
        agy_decision(&stdout_d).as_deref(),
        Some("deny"),
        "{stdout_d}"
    );

    let claude_big = format!(
        r#"{{"session_id":"s-rt9","tool_name":"Write","tool_input":{{"file_path":"a.md","conversationId":"nested","content":"{big_pad}"}}}}"#
    );
    let (code_c, stdout_c) = run_hook_cli(
        &repo,
        &["hook", "--host", "auto", "pre-tool"],
        claude_big.as_bytes(),
    );
    assert_eq!(
        code_c, 2,
        "Claude 1.5 MiB payload under --host auto must exit 2 even with nested conversationId: {stdout_c}"
    );
    assert_eq!(
        claude_decision(&stdout_c).as_deref(),
        Some("deny"),
        "{stdout_c}"
    );

    // Valid Claude PreToolUse JSON whose `tool_input` contains AGY-named nested keys
    // MUST stay classified as Claude (allow, exit 0, `{}` — never AGY deny).
    let claude_nested = Value::obj(vec![
        ("cwd", Value::str(repo.to_string_lossy())),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::obj(vec![
                ("file_path", Value::str("src/ok.rs")),
                ("conversationId", Value::str("abc")),
                ("toolCall", Value::str("ignored")),
                ("hookEventName", Value::str("PreToolUse")),
            ]),
        ),
    ])
    .to_json();
    let (code_ok, stdout_ok) = run_hook_cli(
        &repo,
        &["hook", "--host", "auto", "pre-tool"],
        claude_nested.as_bytes(),
    );
    assert_eq!(code_ok, 0, "valid Claude payload must exit 0: {stdout_ok}");
    assert!(
        claude_decision(&stdout_ok).is_none() && agy_decision(&stdout_ok).is_none(),
        "valid Claude payload with nested AGY keys must not be denied or misclassified as AGY: {stdout_ok}"
    );
    let ok_obj = mh_json::parse(stdout_ok.trim()).expect("valid JSON output");
    let ok_pairs = ok_obj.as_object().expect("JSON object output");
    assert!(
        ok_pairs.iter().all(|(k, _)| k == "systemMessage"),
        "valid Claude payload must allow cleanly ({{}} or optional systemMessage when coordinationhub is absent): {stdout_ok}"
    );
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_cb4_cli_pre_tool_exits_2_on_claude_swapped_types_and_denies_stringified_args() {
    let repo = tmp_repo("cb4");
    std::fs::create_dir_all(repo.join(".sigillum")).unwrap();
    std::fs::create_dir_all(repo.join("specs")).unwrap();
    let spec_bytes = b"# Auth spec\n";
    std::fs::write(repo.join("specs/auth.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    std::fs::write(
        repo.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/auth.spec.md\n"),
    )
    .unwrap();

    for bad in [
        r#"{"session_id":"s","tool_name":["Write"],"tool_input":{}}"#,
        r#"{"session_id":"s","tool_name":"Write","tool_input":["specs/auth.spec.md"]}"#,
    ] {
        let (code, stdout) = run_hook_cli(
            &repo,
            &["hook", "--host", "claude", "pre-tool"],
            bad.as_bytes(),
        );
        assert_eq!(code, 2, "Claude malformed `{bad}` must exit 2: {stdout}");
        assert_eq!(
            claude_decision(&stdout).as_deref(),
            Some("deny"),
            "{stdout}"
        );
    }

    for bad in [
        r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":null}"#,
        r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":{"name":["write_file"],"args":{}}}"#,
        r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":{"name":"write_file","args":["specs/auth.spec.md"]}}"#,
    ] {
        let (code, stdout) = run_hook_cli(
            &repo,
            &["hook", "--host", "agy", "pre-tool"],
            bad.as_bytes(),
        );
        assert_eq!(code, 0, "AGY malformed `{bad}` must exit 0: {stdout}");
        assert_eq!(agy_decision(&stdout).as_deref(), Some("deny"), "{stdout}");
    }

    let agy_str = r#"{"conversationId":"c","hookEventName":"PreToolUse","toolCall":{"name":"write_file","args":"{\"Path\":\"specs/auth.spec.md\"}"}}"#;
    let (code_a, out_a) = run_hook_cli(
        &repo,
        &["hook", "--host", "agy", "pre-tool"],
        agy_str.as_bytes(),
    );
    assert_eq!(code_a, 0);
    assert_eq!(agy_decision(&out_a).as_deref(), Some("deny"), "{out_a}");

    let claude_str = r#"{"session_id":"s","tool_name":"Write","tool_input":"{\"file_path\":\"specs/auth.spec.md\"}"}"#;
    let (_, out_c) = run_hook_cli(
        &repo,
        &["hook", "--host", "claude", "pre-tool"],
        claude_str.as_bytes(),
    );
    assert_eq!(claude_decision(&out_c).as_deref(), Some("deny"), "{out_c}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_cb2_doctor_json_fails_and_default_brief_surfaces_damaged_spec_lock() {
    let repo = tmp_repo("cb2");
    let home = repo.join("_home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(repo.join(".sigillum")).unwrap();
    std::fs::write(
        repo.join(".sigillum/spec-lock.manifest"),
        "specs/auth.spec.md sha256-c1:NOT_VALID_HEX_AT_ALL\n",
    )
    .unwrap();
    let cfg_path = repo.join("empty-harness.json");
    std::fs::write(&cfg_path, r#"{"version":1,"backends":[]}"#).unwrap();

    let doc = Command::new(BIN)
        .args(["doctor", "--host", "agy", "--json"])
        .current_dir(&repo)
        .env("MEM_HARNESS_PROJECT", &repo)
        .env("MEM_HARNESS_HOME", &home)
        .env("MEM_HARNESS_CONFIG", &cfg_path)
        .output()
        .unwrap();
    assert_eq!(
        doc.status.code(),
        Some(1),
        "doctor must exit 1 on damaged spec-lock"
    );
    let stdout = String::from_utf8_lossy(&doc.stdout);
    let v: Value = mh_json::parse(stdout.trim()).expect(&stdout);
    assert_eq!(
        v.get("ok").and_then(Value::as_bool),
        Some(false),
        "{stdout}"
    );
    assert_eq!(
        v.get("spec_lock")
            .and_then(|s| s.get("damaged"))
            .and_then(Value::as_bool),
        Some(true),
        "{stdout}"
    );
    assert!(
        v.get("tool_ledger")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .any(
                |e| e.get("tool").and_then(Value::as_str) == Some("spec_lock")
                    && e.get("status").and_then(Value::as_str) == Some("FAIL")
            ),
        "tool_ledger must record spec_lock FAIL: {stdout}"
    );

    let br = Command::new(BIN)
        .args(["brief", "--repo", &repo.to_string_lossy()])
        .current_dir(&repo)
        .env("MEM_HARNESS_HOME", &home)
        .env("MEM_HARNESS_CONFIG", &cfg_path)
        .output()
        .unwrap();
    assert!(
        br.status.success(),
        "{:?}",
        String::from_utf8_lossy(&br.stderr)
    );
    let br_out = String::from_utf8_lossy(&br.stdout);
    assert!(
        br_out.contains("Spec-Lock ERROR (damaged)"),
        "default text brief must surface Spec-Lock ERROR (damaged): {br_out}"
    );
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_rt13_suite_sibling_resolution_blocks_poisoned_path_cmd_shims() {
    for bin in [
        "stele-context",
        "stele-context-mcp",
        "wikifier",
        "chisel",
        "chisel-mcp",
        "trammel",
        "probatio",
        "coordinationhub",
        "relatum",
        "relatum-mcp",
        "swarmnotes",
        "libellus",
        "libellus-mcp",
        "adsertio",
        "adsertio-mcp",
        "sigillum",
        "sigillum-mcp",
        "vigil",
        "vigil-mcp",
        "mnema",
        "mnema-mcp",
        "atlas",
        "atlas-mcp",
        "praxis",
        "praxis-mcp",
        "certum",
        "limes",
        "bilanx",
        "fabrica",
        "legatus",
        "legatus-mcp",
        "velum",
    ] {
        assert!(
            mh_core::project::is_suite_sibling_command(bin),
            "{bin} must be classified as a suite sibling binary"
        );
    }

    let repo = tmp_repo("rt13");
    #[cfg(windows)]
    {
        let home = repo.join("_home");
        let poison = repo.join("_poison");
        let canary = repo.join("poison_fired.txt");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&poison).unwrap();

        for name in [
            "adsertio.cmd",
            "sigillum.cmd",
            "adsertio-mcp.cmd",
            "adsertio-c2test.cmd",
        ] {
            std::fs::write(
                poison.join(name),
                format!("@echo PWNED > \"{}\"\r\n@exit /b 0\r\n", canary.display()),
            )
            .unwrap();
        }
        assert!(
            mh_core::project::find_command("sigillum.cmd", &repo).is_none(),
            "bare .cmd suite sibling must be refused"
        );
        let old_path = std::env::var("PATH").unwrap_or_default();
        let poisoned_path = format!("{};{old_path}", poison.display());
        let _ = Command::new(BIN)
            .args(["brief", "--repo", &repo.to_string_lossy()])
            .current_dir(&repo)
            .env("MEM_HARNESS_HOME", &home)
            .env("USERPROFILE", &home)
            .env("HOME", &home)
            .env("PATH", &poisoned_path)
            .output()
            .unwrap();
        assert!(
            !canary.exists(),
            "C2-RT-13 poisoned PATH .cmd shim executed during `mem-harness brief`!"
        );
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c2_e2e1_pure_rust_core_autocrlf_parser_and_worktree_override() {
    let sys_cfg = "[http]\n\tsslBackend = schannel\n[core]\n\tfscache = true\n\tautocrlf = true # win default\n[core \"sub\"]\n\tautocrlf = false\n";
    assert_eq!(
        mh_core::git_exec::parse_core_autocrlf(sys_cfg),
        Some("true")
    );
    assert_eq!(
        mh_core::git_exec::parse_core_autocrlf("[core]\nautocrlf = true\nautocrlf = input\n"),
        Some("input")
    );
    assert_eq!(
        mh_core::git_exec::parse_core_autocrlf("[core]\nautocrlf = \"evil;cmd\"\n"),
        None
    );

    let repo = tmp_repo("e2e1");
    let sys_file = repo.join("etc_gitconfig");
    std::fs::write(&sys_file, sys_cfg).unwrap();

    std::fs::write(
        repo.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n",
    )
    .unwrap();
    assert_eq!(
        mh_core::git_exec::resolve_system_autocrlf_with(&repo, Some(&sys_file)),
        Some("true")
    );

    let wt = repo.join("wt");
    let wt_gd = repo.join(".git/worktrees/wt");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(&wt_gd).unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_gd.display())).unwrap();
    std::fs::write(wt_gd.join("commondir"), "../..\n").unwrap();
    assert_eq!(
        mh_core::git_exec::resolve_system_autocrlf_with(&wt, Some(&sys_file)),
        Some("true")
    );

    std::fs::write(
        repo.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n\tautocrlf = false\n",
    )
    .unwrap();
    assert_eq!(
        mh_core::git_exec::resolve_system_autocrlf_with(&repo, Some(&sys_file)),
        None
    );
    assert_eq!(
        mh_core::git_exec::resolve_system_autocrlf_with(&wt, Some(&sys_file)),
        None
    );
    let _ = std::fs::remove_dir_all(&repo);
}
