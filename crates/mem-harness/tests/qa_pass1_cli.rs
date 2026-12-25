//! End-to-end Pass #1 Adversarial QA CLI & MCP subprocess regressions:
//! - `MH-P0-1`: `mem-harness mcp --host agy` launched from `$HOME` (0 spawns, refuses omitted
//!   `project_root` on backend/lint/measure calls, `harness_measure` accepts `project_root`)
//! - `MH-P1-1`: `mem-harness mcp` under `MEM_HARNESS_AGENT_ID=builder-1` refuses `legatus_dispatch`
//! - `MH-P1-5` & `MH-P2-3`: `read-only-tools --host agy --json` mutes `vigil_*` & excludes
//!   `harness_verify_diff`; `doctor --host agy --json` honors `--host` and emits `host_profile`
//! - `MH-P2-1`: `MEM_HARNESS_CACHE_DIR` honored & cross-repo 0-spawn hit despite `TRAMMEL_DB_PATH`

use mh_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-p1qa-cli-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn call_text(resp: &Value) -> String {
    resp.get("result")
        .and_then(|r| r.get("content"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn is_tool_err(resp: &Value) -> bool {
    resp.get("result")
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn write_self_mcp_config(
    cfg_path: &Path,
    inner_cfg: &Path,
    inner_repo: &Path,
    backends: &[(&str, bool)],
) {
    let exe = env!("CARGO_BIN_EXE_mem-harness");
    let entries: Vec<Value> = backends
        .iter()
        .map(|(name, with_trammel_storage)| {
            let mut fields = vec![
                ("name", Value::str(*name)),
                ("kind", Value::str("stdio-mcp")),
                ("command", Value::str(exe)),
                ("args", Value::Array(vec![Value::str("mcp")])),
                (
                    "env",
                    Value::obj(vec![
                        (
                            "MEM_HARNESS_CONFIG",
                            Value::str(inner_cfg.to_string_lossy()),
                        ),
                        (
                            "MEM_HARNESS_PROJECT",
                            Value::str(inner_repo.to_string_lossy()),
                        ),
                    ]),
                ),
            ];
            if *with_trammel_storage {
                fields.push((
                    "storage",
                    Value::obj(vec![
                        ("kind", Value::str("data")),
                        ("env", Value::str("TRAMMEL_DB_PATH")),
                    ]),
                ));
            }
            Value::obj(fields)
        })
        .collect();
    let listed: Vec<Value> = backends
        .iter()
        .map(|(name, _)| Value::str(format!("{name}_*")))
        .collect();
    let cfg = Value::obj(vec![
        ("version", Value::int(1)),
        ("listed_tools", Value::Array(listed)),
        ("backends", Value::Array(entries)),
    ]);
    std::fs::write(cfg_path, cfg.to_json()).unwrap();
}

#[test]
fn mh_p0_1_mcp_from_home_zero_spawns_refuses_omitted_root_and_measure_accepts_project_root() {
    let dir = tmp_dir("p0-1-e2e");
    let repo = dir.join("valid-repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let cache = dir.join("cache");
    let data = dir.join("data");
    let inner_cfg = dir.join("empty.json");
    let outer_cfg = dir.join("outer.json");
    std::fs::write(&inner_cfg, r#"{"version":1,"backends":[]}"#).unwrap();
    write_self_mcp_config(&outer_cfg, &inner_cfg, &repo, &[("stele", false)]);

    let Some(home) = mh_core::project::home() else {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let mut child = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["mcp", "--host", "agy"])
        .current_dir(&home)
        .env("MEM_HARNESS_CONFIG", &outer_cfg)
        .env("MEM_HARNESS_CACHE_DIR", &cache)
        .env("MEM_HARNESS_DATA_DIR", &data)
        .env_remove("MEM_HARNESS_PROJECT")
        .env_remove("MEM_HARNESS_SHORTLIST")
        .env_remove("MEM_HARNESS_ALLOW_HOME_ROOT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |line: &str| -> Value {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        loop {
            let mut buf = String::new();
            assert!(reader.read_line(&mut buf).unwrap() > 0, "mcp exited early");
            let v = mh_json::parse(buf.trim()).unwrap();
            if v.get("id").is_some() {
                return v;
            }
        }
    };

    let _ = rpc(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    let _ = rpc(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#);
    // Allow brief window to confirm zero background discovery spawns occur in $HOME.
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(
        !cache.join("schema-cache").exists(),
        "MH-P0-1: cold discovery must NOT spawn or populate cache from $HOME"
    );

    let r_stele = rpc(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"stele_harness_status","arguments":{}}}"#,
    );
    assert!(
        is_tool_err(&r_stele),
        "omitted project_root must fail: {r_stele:?}"
    );

    let r_lint = rpc(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"harness_lint_brief","arguments":{"text":"Check .gitconfig"}}}"#,
    );
    assert!(
        is_tool_err(&r_lint),
        "harness_lint_brief without project_root must fail: {r_lint:?}"
    );

    let r_meas_no_root = rpc(
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"harness_measure","arguments":{}}}"#,
    );
    assert!(
        is_tool_err(&r_meas_no_root),
        "harness_measure without project_root from $HOME must fail: {r_meas_no_root:?}"
    );

    let meas_ok_req = Value::obj(vec![
        ("jsonrpc", Value::str("2.0")),
        ("id", Value::int(6)),
        ("method", Value::str("tools/call")),
        (
            "params",
            Value::obj(vec![
                ("name", Value::str("harness_measure")),
                (
                    "arguments",
                    Value::obj(vec![("project_root", Value::str(repo.to_string_lossy()))]),
                ),
            ]),
        ),
    ])
    .to_json();
    let r_meas_ok = rpc(&meas_ok_req);
    assert!(
        !is_tool_err(&r_meas_ok),
        "harness_measure with explicit valid project_root must succeed: {r_meas_ok:?}"
    );
    let meas_json = mh_json::parse(&call_text(&r_meas_ok)).unwrap();
    assert!(meas_json.get("runs").is_some(), "{meas_json:?}");

    drop(stdin);
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p1_1_mcp_refuses_legatus_dispatch_when_subagent_env_is_set() {
    let dir = tmp_dir("p1-1-mcp");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let inner_cfg = dir.join("empty.json");
    let outer_cfg = dir.join("outer.json");
    std::fs::write(&inner_cfg, r#"{"version":1,"backends":[]}"#).unwrap();
    write_self_mcp_config(&outer_cfg, &inner_cfg, &repo, &[("legatus", false)]);

    let mut child = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["mcp"])
        .current_dir(&repo)
        .env("MEM_HARNESS_CONFIG", &outer_cfg)
        .env("MEM_HARNESS_CACHE_DIR", dir.join("cache"))
        .env("MEM_HARNESS_DATA_DIR", dir.join("data"))
        .env("MEM_HARNESS_AGENT_ID", "builder-1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |line: &str| -> Value {
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        loop {
            let mut buf = String::new();
            assert!(reader.read_line(&mut buf).unwrap() > 0);
            let v = mh_json::parse(buf.trim()).unwrap();
            if v.get("id").is_some() {
                return v;
            }
        }
    };
    let _ = rpc(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    let r_leg = rpc(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"legatus_dispatch","arguments":{}}}"#,
    );
    assert!(
        is_tool_err(&r_leg),
        "subagent env must deny legatus_dispatch: {r_leg:?}"
    );
    assert!(call_text(&r_leg).contains("lead-only"), "{r_leg:?}");

    let r_meas = rpc(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_measure","arguments":{}}}"#,
    );
    assert!(
        is_tool_err(&r_meas),
        "subagent env must deny harness_measure: {r_meas:?}"
    );

    drop(stdin);
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p2_1_cache_dir_override_and_cross_repo_zero_spawn_hit() {
    let dir = tmp_dir("p2-1-e2e");
    let repo1 = dir.join("repo1");
    let repo2 = dir.join("repo2");
    std::fs::create_dir_all(repo1.join(".git")).unwrap();
    std::fs::create_dir_all(repo2.join(".git")).unwrap();
    let custom_cache = dir.join("custom-cache");
    let data = dir.join("data");
    let inner_cfg = dir.join("empty.json");
    let outer_cfg = dir.join("outer.json");
    std::fs::write(&inner_cfg, r#"{"version":1,"backends":[]}"#).unwrap();
    write_self_mcp_config(
        &outer_cfg,
        &inner_cfg,
        &repo1,
        &[("stele", false), ("trammel", true)],
    );

    // Session 1 in repo1: cold probe writes schema cache into custom_cache/schema-cache.
    let mut c1 = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["mcp"])
        .current_dir(&repo1)
        .env("MEM_HARNESS_CONFIG", &outer_cfg)
        .env("MEM_HARNESS_CACHE_DIR", &custom_cache)
        .env("MEM_HARNESS_DATA_DIR", &data)
        .env_remove("MEM_HARNESS_PROJECT")
        .env_remove("MEM_HARNESS_SHORTLIST")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut in1 = c1.stdin.take().unwrap();
    let mut rd1 = BufReader::new(c1.stdout.take().unwrap());
    for line in [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
    ] {
        writeln!(in1, "{line}").unwrap();
    }
    in1.flush().unwrap();
    let mut got_changed = 0;
    while got_changed < 2 {
        let mut buf = String::new();
        if rd1.read_line(&mut buf).unwrap() == 0 {
            break;
        }
        if buf.contains("list_changed") {
            got_changed += 1;
        }
    }
    drop(in1);
    let _ = c1.wait();

    let cache_files: Vec<_> = std::fs::read_dir(custom_cache.join("schema-cache"))
        .expect("custom MEM_HARNESS_CACHE_DIR/schema-cache must be populated")
        .flatten()
        .collect();
    assert_eq!(
        cache_files.len(),
        2,
        "expected 2 cache files: {cache_files:?}"
    );

    // Session 2 in repo2: MUST get 2/2 cache hits with 0 spawned backends.
    let mut c2 = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["mcp"])
        .current_dir(&repo2)
        .env("MEM_HARNESS_CONFIG", &outer_cfg)
        .env("MEM_HARNESS_CACHE_DIR", &custom_cache)
        .env("MEM_HARNESS_DATA_DIR", &data)
        .env_remove("MEM_HARNESS_PROJECT")
        .env_remove("MEM_HARNESS_SHORTLIST")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut in2 = c2.stdin.take().unwrap();
    let mut rd2 = BufReader::new(c2.stdout.take().unwrap());
    let mut rpc2 = |line: &str| -> Value {
        writeln!(in2, "{line}").unwrap();
        in2.flush().unwrap();
        loop {
            let mut buf = String::new();
            assert!(rd2.read_line(&mut buf).unwrap() > 0);
            let v = mh_json::parse(buf.trim()).unwrap();
            if v.get("id").is_some() {
                return v;
            }
        }
    };
    let _ = rpc2(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    let _ = rpc2(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#);
    let st_reply = rpc2(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_status","arguments":{}}}"#,
    );
    let st = mh_json::parse(&call_text(&st_reply)).unwrap();
    assert_eq!(
        st.get("tools")
            .and_then(|t| t.get("spawned_backends"))
            .and_then(Value::as_i64),
        Some(0),
        "MH-P2-1: repo2 must have 0 spawns: {st:?}"
    );
    assert_eq!(
        st.get("tools")
            .and_then(|t| t.get("cached_backends"))
            .and_then(Value::as_i64),
        Some(2),
        "MH-P2-1: repo2 must get 2/2 cache hits: {st:?}"
    );
    drop(in2);
    let _ = c2.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p2_3_doctor_and_read_only_tools_honor_host_agy() {
    let dir = tmp_dir("p2-3-e2e");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let inner_cfg = dir.join("empty.json");
    let outer_cfg = dir.join("outer.json");
    std::fs::write(&inner_cfg, r#"{"version":1,"backends":[]}"#).unwrap();
    write_self_mcp_config(&outer_cfg, &inner_cfg, &repo, &[("vigil", false)]);

    // 1. doctor --host agy --json reports host_profile: "agy".
    let doc = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["doctor", "--host", "agy", "--json"])
        .current_dir(&repo)
        .env("MEM_HARNESS_CONFIG", &inner_cfg)
        .env("MEM_HARNESS_PROJECT", &repo)
        .output()
        .unwrap();
    assert!(
        doc.status.success(),
        "{}",
        String::from_utf8_lossy(&doc.stderr)
    );
    let doc_json = mh_json::parse(String::from_utf8_lossy(&doc.stdout).trim()).unwrap();
    assert_eq!(
        doc_json.get("host_profile").and_then(Value::as_str),
        Some("agy"),
        "{doc_json:?}"
    );

    // 2. read-only-tools --host agy --json mutes vigil_* and omits harness_verify_diff.
    let ro_agy = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["read-only-tools", "--host", "agy", "--json"])
        .current_dir(&repo)
        .env("MEM_HARNESS_CONFIG", &outer_cfg)
        .env("MEM_HARNESS_PROJECT", &repo)
        .env_remove("MEM_HARNESS_SHORTLIST")
        .output()
        .unwrap();
    assert!(
        ro_agy.status.success(),
        "{}",
        String::from_utf8_lossy(&ro_agy.stderr)
    );
    let ro_json = mh_json::parse(String::from_utf8_lossy(&ro_agy.stdout).trim()).unwrap();
    let allow_agy = ro_json.get("allow_list").and_then(Value::as_str).unwrap();
    assert!(
        !allow_agy.contains("vigil_"),
        "AGY leaked vigil_*: {allow_agy}"
    );
    assert!(
        !allow_agy.contains("harness_verify_diff"),
        "allow_list leaked harness_verify_diff: {allow_agy}"
    );

    // 3. Control: read-only-tools --host claude --json DOES expose vigil_harness_status.
    let ro_cc = Command::new(env!("CARGO_BIN_EXE_mem-harness"))
        .args(["read-only-tools", "--host", "claude", "--json"])
        .current_dir(&repo)
        .env("MEM_HARNESS_CONFIG", &outer_cfg)
        .env("MEM_HARNESS_PROJECT", &repo)
        .env_remove("MEM_HARNESS_SHORTLIST")
        .output()
        .unwrap();
    assert!(ro_cc.status.success());
    let ro_cc_json = mh_json::parse(String::from_utf8_lossy(&ro_cc.stdout).trim()).unwrap();
    let allow_cc = ro_cc_json
        .get("allow_list")
        .and_then(Value::as_str)
        .unwrap();
    assert!(allow_cc.contains("vigil_harness_status"), "{allow_cc}");

    let _ = std::fs::remove_dir_all(&dir);
}
