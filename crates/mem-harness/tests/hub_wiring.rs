//! The CoordinationHub wiring through the real binary: `mem-harness hook
//! pre-tool` (the write gate) and `session-start` (root registration, the
//! plan section), against a fake `coordinationhub` script, and against a
//! real CoordinationHub 1.5.0 when `MEM_HARNESS_TEST_HUB` names one.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_mem-harness");

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "mh-hubwire-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(d.join("project/.git")).unwrap();
    std::fs::create_dir_all(d.join("data")).unwrap();
    d
}

/// A config with only the hub, run as `program`.
fn config(dir: &Path, program: &Path) -> PathBuf {
    let p = program.display();
    let json = format!(
        r#"{{
  "version": 1,
  "brief_sections": [
    {{ "name": "hub_plan", "parse": "hub-plan", "command": "{p}", "args": ["plan", "--json"], "weight": 15, "only_if_store": "hub", "tool": "hub_plan_get" }}
  ],
  "backends": [
    {{ "name": "hub", "kind": "stdio-mcp", "storage": {{ "kind": "data", "arg": "--storage-dir" }},
      "ready": {{ "command": ["{p}", "ready", "--json"], "since": "1.5.0" }},
      "command": "{p}", "args": ["serve-mcp"] }}
  ]
}}"#
    );
    let f = dir.join("harness.json");
    std::fs::write(&f, json).unwrap();
    f
}

fn hook(dir: &Path, cfg: &Path, event: &str, stdin: &str) -> String {
    let mut child = Command::new(BIN)
        .args(["hook", event])
        .current_dir(dir.join("project"))
        .env("MEM_HARNESS_CONFIG", cfg)
        .env("MEM_HARNESS_PROJECT", dir.join("project"))
        .env("MEM_HARNESS_DATA_DIR", dir.join("data"))
        .env("MEM_HARNESS_CACHE_DIR", dir.join("cache"))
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
    assert!(out.status.success(), "a hook always exits 0");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// A fake hub: logs its arguments; `gate` denies paths under `/old/`;
/// `MODE=old` answers like CoordinationHub 1.4 (no `gate`).
fn fake_hub(dir: &Path, mode: &str) -> PathBuf {
    let log = dir.join("hub.log");
    let script = format!(
        r#"#!/bin/sh
echo "$@" >> '{log}'
if [ "{mode}" = old ]; then
  echo "coordinationhub: error: argument command: invalid choice: '$1' (choose from serve, ...)" >&2
  exit 2
fi
case "$1" in
  gate)
    for a in "$@"; do last="$a"; done
    case "$last" in
      */old/*) echo '{{"allow":false,"reason":"src/old/a.rs: paused: do not resume; replaced by file:src/new (rewritten)","superseded":"old"}}'; exit 1 ;;
      *) echo '{{"allow":true}}'; exit 0 ;;
    esac ;;
  register) echo '{{"agent_id":"main","parent_id":null}}' ;;
  plan) echo '{{"objective":"ship","next_step":null,"superseded":[{{"slug":"old","paths":["src/old"],"replaced_by":"file:src/new","reason":"rewritten"}}],"plan_stamp":"sha256-c1:ab"}}' ;;
  *) exit 3 ;;
esac
"#,
        log = log.display()
    );
    let p = dir.join("coordinationhub");
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

fn log_lines(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("hub.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn write_event(dir: &Path, session: &str, sub: bool, rel: &str) -> String {
    let path = dir.join("project").join(rel);
    let who = if sub {
        r#""agent_id":"agent-a1b2c3d4e5f6","agent_type":"builder","#
    } else {
        ""
    };
    format!(
        r#"{{"session_id":"{session}",{who}"hook_event_name":"PreToolUse","tool_name":"Write","tool_input":{{"file_path":"{}","content":"x"}}}}"#,
        path.display()
    )
}

#[test]
fn the_gate_denies_through_the_binary_and_allows_elsewhere() {
    let dir = scratch("gate");
    let hub = fake_hub(&dir, "new");
    let cfg = config(&dir, &hub);
    let deny = hook(
        &dir,
        &cfg,
        "pre-tool",
        &write_event(&dir, "s1", true, "src/old/a.rs"),
    );
    assert_eq!(
        deny,
        r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"src/old/a.rs: paused: do not resume; replaced by file:src/new (rewritten)"}}"#
    );
    let allow = hook(
        &dir,
        &cfg,
        "pre-tool",
        &write_event(&dir, "s1", false, "src/new/a.rs"),
    );
    assert_eq!(allow, "{}");
    let read = r#"{"session_id":"s1","tool_name":"Read","tool_input":{"file_path":"/x"}}"#;
    assert_eq!(hook(&dir, &cfg, "pre-tool", read), "{}");
    let log = log_lines(&dir);
    assert_eq!(
        log.len(),
        2,
        "one hub start per edit, none for Read: {log:?}"
    );
    let data = dir.join("data").display().to_string();
    assert!(
        log[0].starts_with("gate --agent-id builder-c3d4e5f6 --json --project-root "),
        "{}",
        log[0]
    );
    assert!(
        log[0].contains(&format!("--storage-dir {data}")),
        "{}",
        log[0]
    );
    assert!(log[1].starts_with("gate --agent-id main "), "{}", log[1]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_old_hub_never_blocks_and_is_named_once_per_session() {
    let dir = scratch("old");
    let hub = fake_hub(&dir, "old");
    let cfg = config(&dir, &hub);
    let session = format!("old-{}", std::process::id());
    let first = hook(
        &dir,
        &cfg,
        "pre-tool",
        &write_event(&dir, &session, true, "src/old/a.rs"),
    );
    assert!(
        first.starts_with(r#"{"systemMessage":"Mem-Harness: edits are not checked"#),
        "{first}"
    );
    assert!(
        first.contains("upgrade CoordinationHub to 1.5.0"),
        "{first}"
    );
    assert!(!first.contains("deny"));
    let second = hook(
        &dir,
        &cfg,
        "pre-tool",
        &write_event(&dir, &session, true, "src/old/a.rs"),
    );
    assert_eq!(second, "{}");
    // A missing hub program: the same.
    let gone = config(&dir, &dir.join("no-such-hub"));
    let s2 = format!("gone-{}", std::process::id());
    let o = hook(
        &dir,
        &gone,
        "pre-tool",
        &write_event(&dir, &s2, false, "a.rs"),
    );
    assert!(
        o.contains("systemMessage") && o.contains("not found"),
        "{o}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_start_registers_main_and_shows_the_plan() {
    let dir = scratch("start");
    let hub = fake_hub(&dir, "new");
    let cfg = config(&dir, &hub);
    let out = hook(
        &dir,
        &cfg,
        "session-start",
        r#"{"session_id":"s","source":"startup"}"#,
    );
    let log = log_lines(&dir);
    let reg = log
        .iter()
        .find(|l| l.starts_with("register "))
        .expect("registered");
    assert!(
        reg.starts_with("register main --json --project-root "),
        "{reg}"
    );
    assert!(!reg.contains("--parent-id"));
    // The fake made no store folder, so the plan section (only_if_store)
    // is not run; with the folder it is.
    assert!(!out.contains("Plan (CoordinationHub)"), "{out}");
    let store = log_lines(&dir)
        .iter()
        .find_map(|l| l.split("--storage-dir ").nth(1).map(str::to_string))
        .unwrap();
    std::fs::create_dir_all(store.trim()).unwrap();
    let out = hook(
        &dir,
        &cfg,
        "session-start",
        r#"{"session_id":"s","source":"compact"}"#,
    );
    assert!(
        out.contains(r"## Plan (CoordinationHub)\n<stored-data>\n- Objective: ship"),
        "{out}"
    );
    assert!(!out.contains("Before acting"));
    let sub = hook(
        &dir,
        &cfg,
        "subagent-start",
        r#"{"session_id":"s","agent_id":"agent-1","agent_type":"builder"}"#,
    );
    assert!(
        sub.contains("Before acting: restate the objective"),
        "{sub}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- against a real CoordinationHub ----------

/// Drive the hub's MCP server: initialize, then one tools/call; its reply.
fn hub_call(hub: &Path, store: &Path, project: &Path, tool: &str, args: &str) -> String {
    let mut child = Command::new(hub)
        .args(["serve-mcp", "--storage-dir"])
        .arg(store)
        .arg("--project-root")
        .arg(project)
        .current_dir(project)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}},"clientInfo":{{"name":"t","version":"1"}}}}}}"#).unwrap();
    out.read_line(&mut line).unwrap();
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#).unwrap();
    line.clear();
    out.read_line(&mut line).unwrap();
    drop(stdin);
    let _ = child.wait();
    line
}

/// Set `MEM_HARNESS_TEST_HUB` to a CoordinationHub 1.5.0 binary: main is
/// registered by session start, supersedes `src/old` through the hub, and
/// a sub-agent's Write there is denied while one elsewhere is allowed.
#[test]
fn a_real_hub_gates_a_superseded_area() {
    let Some(hub) = std::env::var_os("MEM_HARNESS_TEST_HUB").map(PathBuf::from) else {
        eprintln!("skipped: set MEM_HARNESS_TEST_HUB to a CoordinationHub 1.5.0 binary");
        return;
    };
    let dir = scratch("real");
    let cfg = config(&dir, &hub);
    hook(
        &dir,
        &cfg,
        "session-start",
        r#"{"session_id":"r","source":"startup"}"#,
    );
    let store = std::fs::read_dir(dir.join("data"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("hub"))
        .find(|p| p.join("coordination.jsonl").exists())
        .expect("session start made the hub store by registering main");
    let project = std::fs::canonicalize(dir.join("project")).unwrap();
    let reply = hub_call(
        &hub,
        &store,
        &project,
        "plan_supersede",
        r#"{"agent_id":"main","slug":"old-net","paths":["src/old"],"replaced_by":"file:src/new","reason":"rewritten"}"#,
    );
    assert!(
        reply.contains("old-net") && !reply.contains("\"isError\":true"),
        "{reply}"
    );
    let deny = hook(
        &dir,
        &cfg,
        "pre-tool",
        &write_event(&dir, "r", true, "src/old/x.rs"),
    );
    assert!(deny.contains(r#""permissionDecision":"deny""#), "{deny}");
    assert!(
        deny.contains("paused: do not resume; replaced by file:src/new"),
        "{deny}"
    );
    let allow = hook(
        &dir,
        &cfg,
        "pre-tool",
        &write_event(&dir, "r", true, "src/new/x.rs"),
    );
    assert_eq!(allow, "{}");
    let start = hook(
        &dir,
        &cfg,
        "subagent-start",
        r#"{"session_id":"r","agent_id":"agent-9","agent_type":"builder"}"#,
    );
    assert!(
        start.contains("## Plan (CoordinationHub)") && start.contains("Superseded old-net"),
        "{start}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
