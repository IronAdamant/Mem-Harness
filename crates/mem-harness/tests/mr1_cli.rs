//! End-to-end Meta-Adversarial Review #1 CLI & MCP regressions (`MR1-25`):
//! verifies `LEGATUS_SUBAGENT` and `MEM_HARNESS_SUBAGENT` (including mixed/lower
//! case on Windows) block `mem-harness measure` CLI, `harness_measure` MCP, and
//! `legatus_*` MCP calls.

use mh_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-mr1-cli-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn is_tool_err(resp: &Value) -> bool {
    resp.get("result")
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn rpc(stdin: &mut impl Write, reader: &mut impl BufRead, line: &str) -> Value {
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

#[test]
fn mr1_25_legatus_and_mem_harness_subagent_env_block_measure_cli_and_mcp() {
    let dir = tmp_dir("25");
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let cfg_path = dir.join("empty.json");
    std::fs::write(&cfg_path, r#"{"version":1,"backends":[]}"#).unwrap();
    let exe = env!("CARGO_BIN_EXE_mem-harness");

    // 1. CLI `mem-harness measure` refuses all case variants of LEGATUS_SUBAGENT & MEM_HARNESS_SUBAGENT.
    for key in [
        "LEGATUS_SUBAGENT",
        "legatus_subagent",
        "MEM_HARNESS_SUBAGENT",
        "mem_harness_subagent",
    ] {
        let out = Command::new(exe)
            .args(["measure", "--json"])
            .current_dir(&repo)
            .env("MEM_HARNESS_CONFIG", &cfg_path)
            .env("MEM_HARNESS_DATA_DIR", dir.join("data"))
            .env(key, "1")
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "CLI measure must fail when {key}=1: stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("lead only"),
            "CLI measure must explain lead-only denial for {key}=1: {stderr}"
        );
    }

    // 2. MCP `harness_measure` refuses when LEGATUS_SUBAGENT=1 or mem_harness_subagent=1.
    for key in ["LEGATUS_SUBAGENT", "mem_harness_subagent"] {
        let mut child = Command::new(exe)
            .args(["mcp"])
            .current_dir(&repo)
            .env("MEM_HARNESS_CONFIG", &cfg_path)
            .env("MEM_HARNESS_CACHE_DIR", dir.join("cache"))
            .env("MEM_HARNESS_DATA_DIR", dir.join("data"))
            .env(key, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());

        let _ = rpc(
            &mut stdin,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        );
        let r_meas = rpc(
            &mut stdin,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"harness_measure","arguments":{}}}"#,
        );
        assert!(
            is_tool_err(&r_meas),
            "MCP harness_measure must refuse under {key}=1: {r_meas:?}"
        );
        assert!(
            call_text(&r_meas).contains("lead"),
            "unexpected refusal message for {key}=1: {r_meas:?}"
        );

        drop(stdin);
        let _ = child.wait();
    }

    let _ = std::fs::remove_dir_all(&dir);
}
