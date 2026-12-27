//! Integration tests for Category 1 hook guards:
//! - Ideas 1.1 & 1.4: `.sigillum/spec-lock.manifest` auto-ingestion, ancestor
//!   directory rename/delete blocking, `.sigillum/allowlist.json` protection,
//!   and human-only shell CLI blocking (`sigillum spec-lock init|apply-unlock`,
//!   `adsertio defer`).
//! - Idea 1.3: `chisel_runner_gate` P0 violation turns per-diff reviewer gate RED.
//! - Idea 1.9 & 1.11: `SubagentStart` active handoff brief injection for critics
//!   and `SubagentStop` clean `NEEDS_SCOPE_EXPANSION` / `NEEDS_USER_DECISION` relay.
//! - Idea 1.10: Zero-Reuse Failed-Agent Ratchet across all 3 resume surfaces.
//! - Idea 1.14: Coupling-Zone Epistemic Gate (R0 skips, R1/R2 verifies citations).
//! - Phase 5 Prep: `legatus_*` strictly lead-only in `PreToolUse` (direct, wrapped, shell).

use mh_core::Config;
use mh_hooks::hook::{run_hook_with, Deps};
use mh_hooks::ready::Readiness;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-cat1-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn no_cmd(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<mh_hooks::CmdOut, String> {
    Err(format!("{p} not found"))
}

fn no_feed(_: &str, _: &Path, _: Duration) -> Result<mh_hooks::CmdOut, String> {
    Err("libellus not found".into())
}

fn is_denied(out: &str) -> bool {
    mh_json::parse(out).ok().is_some_and(|v| {
        v.get("hookSpecificOutput")
            .and_then(|h| h.get("permissionDecision"))
            .and_then(Value::as_str)
            == Some("deny")
    })
}

#[test]
fn spec_lock_manifest_ancestor_dir_and_human_cli_gates_are_blocked() {
    let dir = tmp_dir("speclock");
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::create_dir_all(dir.join("specs/auth")).unwrap();
    let spec_bytes = b"# Locked Spec\n";
    std::fs::write(dir.join("specs/auth/jwt.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    std::fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/auth/jwt.spec.md\n"),
    )
    .unwrap();

    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    // 1. Editing a spec-locked file via Write tool -> denied (even with brief.protected empty!).
    let edit_locked = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::obj(vec![(
                "file_path",
                Value::str(dir.join("specs/auth/jwt.spec.md").to_string_lossy()),
            )]),
        ),
    ])
    .to_json();
    let out = run_hook_with(&cfg, &dir, "pre-tool", &edit_locked, &deps).unwrap();
    assert!(is_denied(&out), "{out}");
    assert!(out.contains("spec-lock.manifest"), "{out}");

    // 2. Editing `.sigillum/allowlist.json` -> denied.
    let edit_allow = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Edit")),
        (
            "tool_input",
            Value::obj(vec![(
                "file_path",
                Value::str(dir.join(".sigillum/allowlist.json").to_string_lossy()),
            )]),
        ),
    ])
    .to_json();
    assert!(is_denied(
        &run_hook_with(&cfg, &dir, "pre-tool", &edit_allow, &deps).unwrap()
    ));

    // 3. Renaming ancestor directory `specs` via shell `mv specs specs_old` -> denied!
    let mv_anc = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Bash")),
        (
            "tool_input",
            Value::obj(vec![("command", Value::str("mv specs specs_old"))]),
        ),
    ])
    .to_json();
    let mv_out = run_hook_with(&cfg, &dir, "pre-tool", &mv_anc, &deps).unwrap();
    assert!(is_denied(&mv_out), "{mv_out}");
    assert!(
        mv_out.contains("ancestor") || mv_out.contains("spec-locked"),
        "{mv_out}"
    );

    // 4. Shell `sigillum spec-lock apply-unlock` and `adsertio defer` -> denied!
    for cmd in [
        "sigillum spec-lock init specs/auth/jwt.spec.md",
        "sigillum spec-lock apply-unlock --reason ok",
        "adsertio defer --id c-1 --reason later",
    ] {
        let bash = Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("cwd", Value::str(dir.to_string_lossy())),
            ("tool_name", Value::str("Bash")),
            ("tool_input", Value::obj(vec![("command", Value::str(cmd))])),
        ])
        .to_json();
        assert!(
            is_denied(&run_hook_with(&cfg, &dir, "pre-tool", &bash, &deps).unwrap()),
            "must block `{cmd}`"
        );
    }

    // 5. Lead-only `legatus_*` blocked for sub-agents (direct, wrapped via harness_call, and CLI).
    let leg_direct = r#"{"session_id":"s1","agent_id":"b1","agent_type":"builder","tool_name":"mcp__mem-harness__legatus_dispatch","tool_input":{}}"#;
    assert!(is_denied(
        &run_hook_with(&cfg, &dir, "pre-tool", leg_direct, &deps).unwrap()
    ));
    let leg_wrapped = r#"{"session_id":"s1","agent_id":"b1","agent_type":"builder","tool_name":"mcp__mem-harness__harness_call","tool_input":{"tool":"legatus_dispatch","arguments":{}}}"#;
    assert!(is_denied(
        &run_hook_with(&cfg, &dir, "pre-tool", leg_wrapped, &deps).unwrap()
    ));
    let leg_cli = r#"{"session_id":"s1","agent_id":"b1","agent_type":"builder","tool_name":"Bash","tool_input":{"command":"legatus dispatch --job j1"}}"#;
    assert!(is_denied(
        &run_hook_with(&cfg, &dir, "pre-tool", leg_cli, &deps).unwrap()
    ));
    // Lead (no agent_id) is allowed.
    let leg_lead =
        r#"{"session_id":"s1","tool_name":"mcp__mem-harness__legatus_dispatch","tool_input":{}}"#;
    assert!(!is_denied(
        &run_hook_with(&cfg, &dir, "pre-tool", leg_lead, &deps).unwrap()
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subagent_relay_epistemic_gate_handoff_injection_and_failed_reuse_ratchet() {
    let dir = tmp_dir("lifecycle");
    std::fs::create_dir_all(dir.join(".swarmwork/handoffs")).unwrap();
    std::fs::write(
        dir.join(".swarmwork/handoffs/wave-1.md"),
        "## Objective\nFix parser\n",
    )
    .unwrap();

    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let harness = dir.join("_harness");
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(harness.clone()),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    // 1. SubagentStart for critic injects active handoff brief path.
    let critic_start = r#"{"session_id":"s1","agent_id":"c1","agent_type":"critic"}"#;
    let c_out = run_hook_with(&cfg, &dir, "subagent-start", critic_start, &deps).unwrap();
    assert!(c_out.contains(".swarmwork/handoffs/wave-1.md"), "{c_out}");

    // 2. SubagentStop with clean NEEDS_SCOPE_EXPANSION relay: allowed cleanly & resumable.
    let relay_stop = r###"{"session_id":"s1","agent_id":"b-exp","agent_type":"builder","last_assistant_message":"{\"relay\":\"NEEDS_SCOPE_EXPANSION\",\"wave_id\":\"w1\",\"missing_owning_paths\":[\"src/auth.rs\"],\"causal_rationale\":\"Need error variant\",\"disk_edit_status\":\"clean\"}"}"###;
    assert_eq!(
        run_hook_with(&cfg, &dir, "subagent-stop", relay_stop, &deps).unwrap(),
        "{}"
    );
    // Lead receives the structured relay via prompt-submit news.
    let prompt_out =
        run_hook_with(&cfg, &dir, "prompt-submit", r#"{"session_id":"s1"}"#, &deps).unwrap();
    assert!(
        prompt_out.contains("NEEDS_SCOPE_EXPANSION") && prompt_out.contains("src/auth.rs"),
        "{prompt_out}"
    );
    // Clean scope-expansion builder CAN be resumed under allowlist item #4.
    let resume_exp = r#"{"session_id":"s1","tool_name":"SendMessage","tool_input":{"recipient":"b-exp","message":"approved src/auth.rs"}}"#;
    assert!(!is_denied(
        &run_hook_with(&cfg, &dir, "pre-tool", resume_exp, &deps).unwrap()
    ));

    // 3. SubagentStop with failed=true marks resumable: false -> blocked on all 3 resume surfaces!
    let fail_stop =
        r#"{"session_id":"s1","agent_id":"b-fail","agent_type":"builder","failed":true}"#;
    let _ = run_hook_with(&cfg, &dir, "subagent-stop", fail_stop, &deps).unwrap();
    for resume_req in [
        r#"{"session_id":"s1","tool_name":"SendMessage","tool_input":{"recipient":"b-fail","message":"try again"}}"#,
        r#"{"session_id":"s1","tool_name":"Agent","tool_input":{"resume":"b-fail","prompt":"retry"}}"#,
        r#"{"session_id":"s1","tool_name":"Bash","tool_input":{"command":"agy -r b-fail"}}"#,
    ] {
        assert!(
            is_denied(&run_hook_with(&cfg, &dir, "pre-tool", resume_req, &deps).unwrap()),
            "must block failed resume: {resume_req}"
        );
    }

    // 4. Coupling-Zone Epistemic Gate: R2 without citations blocks once; with #L citation passes.
    let r2_no_cite = r#"{"session_id":"s1","agent_id":"b-r2","agent_type":"builder","risk_tier":"R2","last_assistant_message":"Updated parser."}"#;
    let r2_out = run_hook_with(&cfg, &dir, "subagent-stop", r2_no_cite, &deps).unwrap();
    assert!(r2_out.contains("\"decision\":\"block\""), "{r2_out}");
    let r2_cited = r#"{"session_id":"s1","agent_id":"b-r2","agent_type":"builder","risk_tier":"R2","last_assistant_message":"Updated parser per specs/auth.md#L10-L24."}"#;
    assert_eq!(
        run_hook_with(&cfg, &dir, "subagent-stop", r2_cited, &deps).unwrap(),
        "{}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn shell_gate_waive_and_protected_scope_helpers_work() {
    assert!(mh_hooks::gates::is_shell_gate_waive(
        "mem-harness gate waive --worktree /a --base a --head b --reason ok"
    ));
    assert!(mh_hooks::gates::is_shell_gate_waive(
        r#""C:\Users\me\.cargo\bin\mem-harness.exe" 'gate' "waive" --reason x"#
    ));
    assert!(mh_hooks::gates::is_shell_gate_waive(
        "echo hi && mem-harness gate waive"
    ));
    assert!(!mh_hooks::gates::is_shell_gate_waive(
        "mem-harness gate status"
    ));
    assert!(!mh_hooks::gates::is_shell_gate_waive("cargo test"));

    let mut cfg = Config::builtin();
    cfg.brief.protected = vec!["ci/gate/*.toml".into()];
    let mutated = vec![
        "src/parser/frame.rs".to_string(),
        "ci/gate/policy.toml".to_string(),
    ];
    let prot = mh_hooks::gates::check_protected_scope(&cfg, &mutated);
    assert_eq!(prot.len(), 1);
    assert!(prot[0].contains("ci/gate/policy.toml"));
}
