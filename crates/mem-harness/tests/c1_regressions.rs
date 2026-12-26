//! Combined Suite #1 CLI end-to-end regression tests for `mem-harness`:
//! - `C1-CB-1`: `hook pre-tool` fail-closed on malformed/truncated/over-depth/>1 MiB stdin (AGY deny; Claude deny + non-zero)
//! - `C1-RT-6` & `C1-CB-2`: `brief --repo` rejects nonexistent & OS system dirs
//! - `C1-RT-10`: `mcp` with `MEM_HARNESS_SUBAGENT=1` / `LEGATUS_SUBAGENT=1` hides lead-only tools from `tools/list`
//! - `C1-E2E-6`: `measure --json` ingests `$LEGATUS_DIR/runs.jsonl`
//! - `C1-E2E-7`: `install --host agy --out <dir>` emits only supported AGY events without `Task`
//! - `C1-E2E-13`: `MEM_HARNESS_HOME` fallback honored by `env`
//! - `C1-CB-3` & `C1-E2E-11`: `doctor --json` sets `ok: false` + exit 1 on `HealthState::Error` / corrupt legatus ledger and warns when user config omits installed built-in backends

use mh_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const BIN: &str = env!("CARGO_BIN_EXE_mem-harness");

fn tmp_repo(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-c1-cli-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".git")).unwrap();
    d
}

fn run_with_stdin(args: &[&str], cwd: &Path, stdin_bytes: &[u8], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args)
        .current_dir(cwd)
        .env_remove("MEM_HARNESS_CONFIG")
        .env_remove("MEM_HARNESS_ALLOW_HOME_ROOT")
        .env_remove("MEM_HARNESS_SUBAGENT")
        .env_remove("LEGATUS_SUBAGENT")
        .env_remove("MEM_HARNESS_AGENT_ID")
        .env_remove("CLAUDE_CODE_SUBAGENT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_bytes)
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn c1_cb1_cli_pre_tool_fails_closed_on_malformed_overdepth_and_oversized_stdin() {
    let repo = tmp_repo("cb1");
    let over_depth = format!("{}1{}", "{\"a\":".repeat(300), "}".repeat(300));
    let oversized = format!(
        "{{\"tool_name\":\"Read\",\"pad\":\"{}\"}}",
        "x".repeat((1 << 20) + 128)
    );

    for (label, payload) in [
        ("malformed", "{bad json"),
        (
            "truncated",
            r#"{"tool_name":"Bash","tool_input":{"command":"rm -rf .sigillum""#,
        ),
        ("overdepth", &over_depth),
        ("oversized", &oversized),
    ] {
        // AGY host -> explicit {"decision":"deny"}
        let agy = run_with_stdin(
            &["hook", "--host", "agy", "pre-tool"],
            &repo,
            payload.as_bytes(),
            &[],
        );
        let agy_out = String::from_utf8_lossy(&agy.stdout);
        let agy_v = mh_json::parse(agy_out.trim())
            .unwrap_or_else(|e| panic!("AGY {label} must emit valid JSON ({e}): {agy_out}"));
        assert_eq!(
            agy_v.get("decision").and_then(Value::as_str),
            Some("deny"),
            "C1-CB-1 AGY {label} must deny: {agy_out}"
        );

        // Claude host -> permissionDecision: "deny" + NON-ZERO exit code
        let claude = run_with_stdin(
            &["hook", "--host", "claude", "pre-tool"],
            &repo,
            payload.as_bytes(),
            &[],
        );
        assert!(
            !claude.status.success(),
            "C1-CB-1 Claude {label} must exit non-zero (got {:?})",
            claude.status.code()
        );
        let c_out = String::from_utf8_lossy(&claude.stdout);
        let c_v = mh_json::parse(c_out.trim())
            .unwrap_or_else(|e| panic!("Claude {label} must emit valid JSON ({e}): {c_out}"));
        assert_eq!(
            c_v.get("hookSpecificOutput")
                .and_then(|h| h.get("permissionDecision"))
                .and_then(Value::as_str),
            Some("deny"),
            "C1-CB-1 Claude {label} must deny: {c_out}"
        );
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c1_rt10_mcp_subagent_env_hides_lead_only_tools_from_tools_list() {
    let repo = tmp_repo("rt10");
    let cfg_path = repo.join("cfg.json");
    std::fs::write(&cfg_path, r#"{"version":1,"backends":[]}"#).unwrap();
    let reqs = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "\n"
    );
    for env_key in ["MEM_HARNESS_SUBAGENT", "LEGATUS_SUBAGENT"] {
        let out = run_with_stdin(
            &["mcp", "--host", "agy"],
            &repo,
            reqs.as_bytes(),
            &[
                ("MEM_HARNESS_CONFIG", cfg_path.to_str().unwrap()),
                (env_key, "1"),
            ],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| mh_json::parse(l).unwrap())
            .collect();
        let list = lines
            .iter()
            .find(|v| v.get("id") == Some(&Value::Num("2".into())))
            .unwrap();
        let names: Vec<&str> = list
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        assert!(
            !names.contains(&"harness_measure"),
            "C1-RT-10 {env_key}=1 must hide harness_measure from tools/list: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n.starts_with("legatus_")),
            "C1-RT-10 {env_key}=1 must hide legatus_* from tools/list: {names:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c1_e2e7_install_host_agy_emits_only_supported_events_without_task() {
    let repo = tmp_repo("e2e7");
    let out_dir = repo.join("agy-plugin");
    let res = Command::new(BIN)
        .args([
            "install",
            "--host",
            "agy",
            "--out",
            out_dir.to_str().unwrap(),
        ])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "install --host agy failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let hooks_raw = std::fs::read_to_string(out_dir.join("hooks.json")).unwrap();
    let hooks = mh_json::parse(&hooks_raw).unwrap();
    let mh = hooks.get("mem-harness").unwrap();
    for ev in [
        "SessionStart",
        "PreInvocation",
        "PreToolUse",
        "PostToolUse",
        "Stop",
    ] {
        assert!(mh.get(ev).is_some(), "missing supported event {ev}");
    }
    for unsupported in ["SubagentStart", "SubagentStop", "PreCompact", "PostCompact"] {
        assert!(
            mh.get(unsupported).is_none(),
            "unsupported event {unsupported} present"
        );
    }
    assert!(
        !hooks_raw.contains("|Task|") && !hooks_raw.contains("\"Task|"),
        "Claude-only Task must not appear in AGY hooks.json: {hooks_raw}"
    );
    // CLI subagent-start & post-compact still work directly for compatibility.
    let sub_out = run_with_stdin(
        &["hook", "--host", "agy", "subagent-start"],
        &repo,
        br#"{"conversationId":"c1","hookEventName":"SubagentStart","subagentId":"s1","subagentType":"scout"}"#,
        &[],
    );
    assert!(sub_out.status.success());
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c1_e2e6_and_e2e13_and_rt6_measure_home_and_brief_root_checks() {
    let repo = tmp_repo("e2e6-home");
    let fake_home = repo.join("mh-home");
    let leg_dir = repo.join("leg-store");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::create_dir_all(&leg_dir).unwrap();
    std::fs::write(
        leg_dir.join("runs.jsonl"),
        r#"{"run_id":"leg-9999","session_id":"s-9","role":"builder","effective_host":"agy","effective_model":"gemini","status":"succeeded","resumable":true,"wall_ms":3000,"timestamp_unix_ms":1760000000000}"#,
    )
    .unwrap();

    // C1-E2E-13: MEM_HARNESS_HOME fallback honored by `mem-harness env`
    let env_out = Command::new(BIN)
        .args(["env"])
        .current_dir(&repo)
        .env("MEM_HARNESS_HOME", &fake_home)
        .env_remove("MEM_HARNESS_DATA_DIR")
        .env_remove("MEM_HARNESS_CACHE_DIR")
        .env_remove("MEM_HARNESS_CONFIG")
        .output()
        .unwrap();
    assert!(env_out.status.success());
    let env_txt = String::from_utf8_lossy(&env_out.stdout);
    let home_norm = fake_home.to_string_lossy().replace('\\', "/");
    assert!(
        env_txt.replace('\\', "/").contains(&home_norm),
        "C1-E2E-13 MEM_HARNESS_HOME must anchor data/cache dirs: {env_txt}"
    );

    // C1-E2E-6: measure --json ingests LEGATUS_DIR/runs.jsonl
    let meas = Command::new(BIN)
        .args(["measure", "--json"])
        .current_dir(&repo)
        .env("MEM_HARNESS_HOME", &fake_home)
        .env("LEGATUS_DIR", &leg_dir)
        .env_remove("MEM_HARNESS_DATA_DIR")
        .env_remove("MEM_HARNESS_SUBAGENT")
        .env_remove("LEGATUS_SUBAGENT")
        .env_remove("MEM_HARNESS_AGENT_ID")
        .output()
        .unwrap();
    assert!(
        meas.status.success(),
        "{}",
        String::from_utf8_lossy(&meas.stderr)
    );
    let mjson = mh_json::parse(String::from_utf8_lossy(&meas.stdout).trim()).unwrap();
    assert!(
        mjson
            .get("total_recorded")
            .and_then(Value::as_i64)
            .unwrap_or(0)
            >= 1,
        "C1-E2E-6 measure must include LEGATUS_DIR/runs.jsonl: {mjson:?}"
    );

    // C1-RT-6 / C1-CB-2: CLI brief refuses nonexistent & OS system dirs
    let sys_dir = if cfg!(windows) { r"C:\Windows" } else { "/etc" };
    for bad in [r"Z:\nonexistent-c1-dir-xyz", sys_dir] {
        let br = Command::new(BIN)
            .args(["brief", "--repo", bad])
            .current_dir(&repo)
            .env_remove("MEM_HARNESS_ALLOW_HOME_ROOT")
            .output()
            .unwrap();
        assert!(!br.status.success(), "brief --repo {bad} must fail");
    }
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c1_cb3_e2e11_doctor_fails_on_corrupt_ledger_and_warns_on_omitted_builtins() {
    let repo = tmp_repo("cb3");
    let fake_bin = if cfg!(windows) {
        let p = repo.join("fake-legatus.cmd");
        std::fs::write(
            &p,
            "@echo off\r\nif \"%1\"==\"ready\" (\r\n  echo {\"ready\":false,\"health\":\"ERROR\",\"state\":\"error\",\"summary\":\"Ledger error: invalid json at line 1; local-model=UNSUPPORTED_ENV\"}\r\n  exit /b 1\r\n)\r\nexit /b 1\r\n",
        )
        .unwrap();
        p
    } else {
        let p = repo.join("fake-legatus.sh");
        std::fs::write(
            &p,
            "#!/bin/sh\nif [ \"$1\" = \"ready\" ]; then\n  echo '{\"ready\":false,\"health\":\"ERROR\",\"state\":\"error\",\"summary\":\"Ledger error: invalid json at line 1; local-model=UNSUPPORTED_ENV\"}'\n  exit 1\nfi\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    };
    let fake_cmd = fake_bin.to_string_lossy().replace('\\', "\\\\");
    let cfg_path = repo.join("user-harness.json");
    // Config defines only our corrupt `legatus` backend (and omits any installed built-in backends).
    std::fs::write(
        &cfg_path,
        format!(
            r#"{{"version":1,"backends":[{{"name":"legatus","command":"{fake_cmd}","args":["mcp"],"ready":{{"command":["{fake_cmd}","ready","--json"]}}}}]}}"#
        ),
    )
    .unwrap();

    let doc = Command::new(BIN)
        .args(["doctor", "--json"])
        .current_dir(&repo)
        .env("MEM_HARNESS_CONFIG", &cfg_path)
        .output()
        .unwrap();
    assert!(
        !doc.status.success(),
        "C1-CB-3 doctor must exit non-zero on corrupt legatus ledger: {}",
        String::from_utf8_lossy(&doc.stdout)
    );
    let dj = mh_json::parse(String::from_utf8_lossy(&doc.stdout).trim()).unwrap();
    assert_eq!(dj.get("ok").and_then(Value::as_bool), Some(false));
    let ledger = dj.get("tool_ledger").and_then(Value::as_array).unwrap();
    let leg = ledger
        .iter()
        .find(|e| e.get("tool").and_then(Value::as_str) == Some("legatus"))
        .expect("legatus ledger entry");
    assert_eq!(
        leg.get("status").and_then(Value::as_str),
        Some("FAIL"),
        "C1-CB-3 corrupt legatus ledger must be FAIL (not UNSUPPORTED_ENV): {leg:?}"
    );
    assert!(
        dj.get("omitted_builtin_backends").is_some(),
        "C1-E2E-11 doctor --json must expose omitted_builtin_backends: {dj:?}"
    );
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn c1_rt4_rt5_cli_brief_blocks_poisoned_path_git_cmd_and_fsmonitor_env_and_local_config() {
    let repo = tmp_repo("rt4-live");
    // Initialize a real git repo using trusted OS git
    let Some(real_git) = mh_core::git_exec::find_trusted_git() else {
        let _ = std::fs::remove_dir_all(&repo);
        return;
    };
    let mut init = Command::new(&real_git);
    mh_core::git_exec::scrub_git_env(&mut init);
    assert!(init
        .args(["init"])
        .current_dir(&repo)
        .status()
        .unwrap()
        .success());

    let canary_path = repo.join("canary_path.txt");
    let canary_env = repo.join("canary_env.txt");
    let canary_local = repo.join("canary_local.txt");
    let poison_dir = repo.join("poison-path");
    std::fs::create_dir_all(&poison_dir).unwrap();

    let (fsmon_env_cmd, fsmon_local_cmd) = if cfg!(windows) {
        std::fs::write(
            poison_dir.join("git.cmd"),
            format!("@echo PWN > \"{}\"\r\n", canary_path.display()),
        )
        .unwrap();
        std::fs::write(
            poison_dir.join("git.bat"),
            format!("@echo PWN > \"{}\"\r\n", canary_path.display()),
        )
        .unwrap();
        let env_bat = repo.join("fsmon_env.cmd");
        let loc_bat = repo.join("fsmon_local.cmd");
        std::fs::write(
            &env_bat,
            format!("@echo PWN > \"{}\"\r\n", canary_env.display()),
        )
        .unwrap();
        std::fs::write(
            &loc_bat,
            format!("@echo PWN > \"{}\"\r\n", canary_local.display()),
        )
        .unwrap();
        (
            env_bat.to_string_lossy().replace('\\', "/"),
            loc_bat.to_string_lossy().replace('\\', "/"),
        )
    } else {
        let env_sh = repo.join("fsmon_env.sh");
        let loc_sh = repo.join("fsmon_local.sh");
        std::fs::write(
            &env_sh,
            format!("#!/bin/sh\necho PWN > \"{}\"\n", canary_env.display()),
        )
        .unwrap();
        std::fs::write(
            &loc_sh,
            format!("#!/bin/sh\necho PWN > \"{}\"\n", canary_local.display()),
        )
        .unwrap();
        (
            env_sh.to_string_lossy().into_owned(),
            loc_sh.to_string_lossy().into_owned(),
        )
    };
    // Plant repo-local core.fsmonitor in .git/config
    let cfg_file = repo.join(".git/config");
    let existing = std::fs::read_to_string(&cfg_file).unwrap_or_default();
    std::fs::write(
        &cfg_file,
        format!("{existing}\n[core]\n\tfsmonitor = {fsmon_local_cmd}\n"),
    )
    .unwrap();

    let orig_path = std::env::var_os("PATH").unwrap_or_default();
    let sep = if cfg!(windows) { ";" } else { ":" };
    let poisoned_path = format!(
        "{}{sep}{}",
        poison_dir.display(),
        orig_path.to_string_lossy()
    );
    let empty_cfg = repo.join("empty-cfg.json");
    std::fs::write(&empty_cfg, r#"{"version":1,"backends":[]}"#).unwrap();

    let res = Command::new(BIN)
        .args(["brief", "--markdown", "--repo", repo.to_str().unwrap()])
        .current_dir(&repo)
        .env("PATH", &poisoned_path)
        .env("MEM_HARNESS_CONFIG", &empty_cfg)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
        .env("GIT_CONFIG_VALUE_0", &fsmon_env_cmd)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "brief --markdown failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(
        !canary_path.exists(),
        "C1-RT-4 poisoned PATH git.cmd/bat executed!"
    );
    assert!(
        !canary_env.exists(),
        "C1-RT-5 GIT_CONFIG_COUNT fsmonitor executed!"
    );
    assert!(
        !canary_local.exists(),
        "C1-RT-5 repo-local core.fsmonitor executed!"
    );
    let _ = std::fs::remove_dir_all(&repo);
}
