//! Integration tests for Mem-Harness v0.13.0 Section 2.1.1 / 2.1.2 / 2.1.3
//! hooks: active `brief.protected` denial, Non-IC coordinator mode, post-run
//! `write_set` git delta check (including shell writes), identical Chisel
//! `verification_contract` injection, mechanical critic short-circuit
//! (`critic_invocations == 0`), `DISPOSED` session tracking, 0-token root
//! activation, and Two-Phase Closure sequencing.

use mh_core::Config;
use mh_hooks::hook::{run_hook_with, Deps};
use mh_hooks::ready::Readiness;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-s2-{}-{tag}-{nanos}", std::process::id()));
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

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must run");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_git_repo(tag: &str) -> PathBuf {
    let dir = tmp_dir(tag);
    git_ok(&dir, &["init", "-q"]);
    git_ok(&dir, &["config", "user.email", "test@example.com"]);
    git_ok(&dir, &["config", "user.name", "Test"]);
    std::fs::create_dir_all(dir.join("src").join("parser")).unwrap();
    std::fs::create_dir_all(dir.join("src").join("auth")).unwrap();
    std::fs::create_dir_all(dir.join("ci").join("gate")).unwrap();
    std::fs::write(dir.join("src/parser/lib.rs"), "pub fn parse() {}\n").unwrap();
    std::fs::write(dir.join("src/auth/jwt.rs"), "pub fn verify() {}\n").unwrap();
    std::fs::write(dir.join("ci/gate/policy.toml"), "strict = true\n").unwrap();
    git_ok(&dir, &["add", "."]);
    git_ok(&dir, &["commit", "-q", "-m", "initial"]);
    dir
}

fn ctx(out: &str) -> String {
    mh_json::parse(out)
        .ok()
        .and_then(|v| {
            v.get("hookSpecificOutput")
                .and_then(|h| h.get("additionalContext"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

#[test]
fn pre_tool_actively_denies_brief_protected_even_without_hub() {
    let dir = tmp_dir("protected");
    let mut cfg = Config::builtin();
    cfg.brief.protected = vec!["ci/gate/*.toml".into(), "Cargo.lock".into()];
    // Remove hub backend to prove brief.protected is enforced directly, not only via hub.
    cfg.backends.retain(|b| b.name != "hub");

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    let target = dir.join("ci").join("gate").join("policy.toml");
    let stdin = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Edit")),
        (
            "tool_input",
            Value::obj(vec![("file_path", Value::str(target.to_string_lossy()))]),
        ),
    ])
    .to_json();

    let out = run_hook_with(&cfg, &dir, "pre-tool", &stdin, &deps).unwrap();
    let v = mh_json::parse(&out).unwrap();
    let h = v.get("hookSpecificOutput").unwrap();
    assert_eq!(
        h.get("permissionDecision").and_then(Value::as_str),
        Some("deny"),
        "{out}"
    );
    let why = h
        .get("permissionDecisionReason")
        .and_then(Value::as_str)
        .unwrap();
    assert!(
        why.contains("brief.protected") && why.contains("ci/gate/policy.toml"),
        "{why}"
    );

    // Non-protected path is allowed.
    let ok_path = dir.join("src").join("lib.rs");
    let ok_in = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Edit")),
        (
            "tool_input",
            Value::obj(vec![("file_path", Value::str(ok_path.to_string_lossy()))]),
        ),
    ])
    .to_json();
    assert_eq!(
        run_hook_with(&cfg, &dir, "pre-tool", &ok_in, &deps).unwrap(),
        "{}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn non_ic_coordinator_mode_denies_coordinator_writes_but_allows_builders() {
    let dir = tmp_dir("non-ic");
    let mut cfg = Config::builtin();
    cfg.brief.coordinator_non_ic = true;
    cfg.backends.retain(|b| b.name != "hub");

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    let main_edit =
        r#"{"session_id":"s1","tool_name":"Write","tool_input":{"file_path":"src/lib.rs"}}"#;
    let out = run_hook_with(&cfg, &dir, "pre-tool", main_edit, &deps).unwrap();
    assert!(out.contains(r#""permissionDecision":"deny""#), "{out}");
    assert!(out.contains("Non-IC coordinator mode"), "{out}");

    let coord_edit = r#"{"session_id":"s1","agent_id":"c1","agent_type":"coordinator","tool_name":"Edit","tool_input":{"file_path":"src/lib.rs"}}"#;
    let out2 = run_hook_with(&cfg, &dir, "pre-tool", coord_edit, &deps).unwrap();
    assert!(out2.contains(r#""permissionDecision":"deny""#), "{out2}");

    let builder_edit = r#"{"session_id":"s1","agent_id":"b1","agent_type":"builder","tool_name":"Edit","tool_input":{"file_path":"src/lib.rs"}}"#;
    assert_eq!(
        run_hook_with(&cfg, &dir, "pre-tool", builder_edit, &deps).unwrap(),
        "{}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn subagent_stop_flags_shell_mutated_out_of_scope_write_set_fail_closed() {
    let repo = init_git_repo("writeset");
    let aux = tmp_dir("writeset-state");
    let mut cfg = Config::builtin();
    cfg.brief.command_timeout_s = 5;
    cfg.brief.save_handbacks = false;
    cfg.brief.quiet_minutes = 0;
    cfg.brief.protected = vec!["ci/gate/*.toml".into()];
    cfg.brief.praxis_mode = "off".into();
    cfg.stores.clear();

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &mh_hooks::run_command,
        ready: &ready,
        harness: Some(aux.join("_harness")),
        state: aux.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    let start_in = r#"{"session_id":"s1","agent_id":"b7","agent_type":"builder","write_set":["src/parser/*"]}"#;
    let _ = run_hook_with(&cfg, &repo, "subagent-start", start_in, &deps).unwrap();

    // Mutate an in-scope file -> SubagentStop must pass cleanly.
    std::fs::write(
        repo.join("src/parser/lib.rs"),
        "pub fn parse() { /* ok */ }\n",
    )
    .unwrap();
    let stop_in = r#"{"session_id":"s1","agent_id":"b7","agent_type":"builder","last_assistant_message":"Done."}"#;
    assert_eq!(
        run_hook_with(&cfg, &repo, "subagent-stop", stop_in, &deps).unwrap(),
        "{}"
    );

    // Start a second builder with narrow write_set and simulate shell writes outside scope + protected file.
    let start_in2 = r#"{"session_id":"s1","agent_id":"b8","agent_type":"builder","write_set":["src/parser/*"]}"#;
    let _ = run_hook_with(&cfg, &repo, "subagent-start", start_in2, &deps).unwrap();
    std::fs::write(
        repo.join("src/auth/jwt.rs"),
        "pub fn verify() { /* hacked */ }\n",
    )
    .unwrap();
    std::fs::write(repo.join("ci/gate/policy.toml"), "strict = false\n").unwrap();

    let stop_in2 = r#"{"session_id":"s1","agent_id":"b8","agent_type":"builder","last_assistant_message":"Done."}"#;
    let out = run_hook_with(&cfg, &repo, "subagent-stop", stop_in2, &deps).unwrap();
    let v = mh_json::parse(&out).unwrap();
    assert_eq!(
        v.get("decision").and_then(Value::as_str),
        Some("block"),
        "{out}"
    );
    let reason = v.get("reason").and_then(Value::as_str).unwrap();
    assert!(reason.contains("src/auth/jwt.rs"), "{reason}");
    assert!(reason.contains("ci/gate/policy.toml"), "{reason}");
    assert!(reason.contains("brief.protected"), "{reason}");
    assert!(reason.contains("out-of-scope write_set"), "{reason}");

    let _ = std::fs::remove_dir_all(&repo);
    let _ = std::fs::remove_dir_all(&aux);
}

#[test]
fn mechanical_critic_short_circuit_and_disposed_session_tracking() {
    let dir = tmp_dir("critic-disposed");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.save_handbacks = false;
    cfg.brief.quiet_minutes = 0;

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    // 1. Observe red mechanical gate from trammel_verify_step in PostToolUse.
    let fail_gate = r#"{"session_id":"s9","tool_name":"mcp__mem-harness__trammel_verify_step","tool_response":{"passed":false,"error":"cargo test failed"}}"#;
    assert_eq!(
        run_hook_with(&cfg, &dir, "post-tool", fail_gate, &deps).unwrap(),
        "{}"
    );
    assert_eq!(mh_hooks::gates::critic_invocations(&deps.state, "s9"), 0);

    // PreToolUse blocks critic dispatch while red.
    let dispatch =
        r#"{"session_id":"s9","tool_name":"Agent","tool_input":{"subagent_type":"critic"}}"#;
    let denied = run_hook_with(&cfg, &dir, "pre-tool", dispatch, &deps).unwrap();
    assert!(
        denied.contains(r#""permissionDecision":"deny""#),
        "{denied}"
    );
    assert!(denied.contains("critic_invocations == 0"), "{denied}");

    // SubagentStart short-circuits critic directly and keeps critic_invocations == 0.
    let start_critic = r#"{"session_id":"s9","agent_id":"c1","agent_type":"critic"}"#;
    let sc = ctx(&run_hook_with(&cfg, &dir, "subagent-start", start_critic, &deps).unwrap());
    assert!(sc.contains("critic_invocations == 0"), "{sc}");
    assert_eq!(mh_hooks::gates::critic_invocations(&deps.state, "s9"), 0);

    // 2. Mechanical gate turns green -> critic allowed & invocation counted.
    let pass_gate = r#"{"session_id":"s9","tool_name":"mcp__mem-harness__trammel_verify_step","tool_response":{"passed":true}}"#;
    let _ = run_hook_with(&cfg, &dir, "post-tool", pass_gate, &deps).unwrap();
    assert_eq!(
        run_hook_with(&cfg, &dir, "pre-tool", dispatch, &deps).unwrap(),
        "{}"
    );
    let ok_critic = ctx(&run_hook_with(&cfg, &dir, "subagent-start", start_critic, &deps).unwrap());
    assert!(ok_critic.contains("## Role card (critic)"), "{ok_critic}");
    assert!(ok_critic.contains("UNTRUSTED INPUT"), "{ok_critic}");
    assert_eq!(mh_hooks::gates::critic_invocations(&deps.state, "s9"), 1);

    // 3. Timed-out subagent stop marks agent DISPOSED; resume is denied.
    let timed_out =
        r#"{"session_id":"s9","agent_id":"b-crash","agent_type":"builder","timed_out":true}"#;
    let _ = run_hook_with(&cfg, &dir, "subagent-stop", timed_out, &deps).unwrap();
    let resume = r#"{"session_id":"s9","tool_name":"Agent","tool_input":{"resume":"b-crash"}}"#;
    let deny_resume = run_hook_with(&cfg, &dir, "pre-tool", resume, &deps).unwrap();
    assert!(
        deny_resume.contains(r#""permissionDecision":"deny""#),
        "{deny_resume}"
    );
    assert!(deny_resume.contains("DISPOSED"), "{deny_resume}");

    let start_disposed = r#"{"session_id":"s9","agent_id":"b-crash","agent_type":"builder"}"#;
    let stop_msg =
        ctx(&run_hook_with(&cfg, &dir, "subagent-start", start_disposed, &deps).unwrap());
    assert!(
        stop_msg.contains("DISPOSED") && stop_msg.contains("never be resumed"),
        "{stop_msg}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn verification_contract_injected_identically_into_builder_and_critic() {
    let dir = tmp_dir("vc-shared");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.save_handbacks = false;
    cfg.brief.quiet_minutes = 0;

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    // Observe chisel_diff_impact with a Contract 5 verification_contract.
    let chisel_post = r#"{"session_id":"s4","tool_name":"mcp__mem-harness__chisel_diff_impact","tool_response":{"passed":true,"verification_contract":{"risk_tier":"R2","elevation_reasons":["critical path match: src/auth/jwt.rs"],"required_oracles":["cargo test","diff_suppression_guard","probatio_mutate_diff"],"critic_blocking_scope":{"enforce_full_sanitizer_matrix":true,"enforce_adversarial_gate_redteam":true,"enforce_zero_silent_p2":true,"max_remediation_cycles":2}}}}"#;
    let _ = run_hook_with(&cfg, &dir, "post-tool", chisel_post, &deps).unwrap();

    let builder_ctx = ctx(
        &run_hook_with(
            &cfg,
            &dir,
            "subagent-start",
            r#"{"session_id":"s4","agent_id":"b1","agent_type":"builder","domain_packs":["r-101#rust-zero-deps"]}"#,
            &deps,
        )
        .unwrap(),
    );
    let critic_ctx = ctx(
        &run_hook_with(
            &cfg,
            &dir,
            "subagent-start",
            r#"{"session_id":"s4","agent_id":"c1","agent_type":"critic","domain_packs":["r-101#rust-zero-deps"]}"#,
            &deps,
        )
        .unwrap(),
    );

    let extract_vc = |text: &str| -> String {
        let start = text.find("## Verification Contract (Chisel)").unwrap();
        let rest = &text[start..];
        let end = rest.find("\n\n").unwrap_or(rest.len());
        rest[..end].to_string()
    };
    let b_block = extract_vc(&builder_ctx);
    let c_block = extract_vc(&critic_ctx);
    assert_eq!(
        b_block, c_block,
        "builder and critic must share identical verification_contract"
    );
    assert!(b_block.contains("risk_tier: R2") && b_block.contains("probatio_mutate_diff"));
    assert!(builder_ctx.contains("r-101#rust-zero-deps"));
    assert!(critic_ctx.contains("r-101#rust-zero-deps"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zero_token_root_activation_and_two_phase_closure_warning() {
    let repo = init_git_repo("zero-token");
    let mut cfg = Config::builtin();
    cfg.brief.command_timeout_s = 5;

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &mh_hooks::run_command,
        ready: &ready,
        harness: Some(repo.join("_harness")),
        state: repo.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    // Non-coding prompt emits 0 tokens ({}) on session-start and prompt-submit.
    let qa = r#"{"session_id":"s1","prompt":"What is the capital of France?"}"#;
    assert_eq!(
        run_hook_with(&cfg, &repo, "session-start", qa, &deps).unwrap(),
        "{}"
    );
    assert_eq!(
        run_hook_with(&cfg, &repo, "prompt-submit", qa, &deps).unwrap(),
        "{}"
    );

    // Coding prompt activates normally on session-start.
    let code = r#"{"session_id":"s1","prompt":"Fix the parser bug in src/parser/lib.rs"}"#;
    let active = run_hook_with(&cfg, &repo, "session-start", code, &deps).unwrap();
    assert!(
        ctx(&active).contains("# Mem-Harness brief for main"),
        "{active}"
    );

    // Two-Phase Closure: dirty product file + wikifier_record_change emits warning.
    std::fs::write(
        repo.join("src/parser/lib.rs"),
        "pub fn parse() { /* uncommitted */ }\n",
    )
    .unwrap();
    let sync = r#"{"session_id":"s1","tool_name":"mcp__mem-harness__wikifier_record_change"}"#;
    let warn = ctx(&run_hook_with(&cfg, &repo, "post-tool", sync, &deps).unwrap());
    assert!(
        warn.contains("Two-Phase Closure") && warn.contains("Phase 1"),
        "{warn}"
    );

    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn real_trammel_verify_step_clears_red_gate_and_non_fail_ledger_sets_red() {
    let dir = tmp_dir("real-trammel");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.save_handbacks = false;
    cfg.brief.quiet_minutes = 0;

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    let critic_dispatch =
        r#"{"session_id":"s-tr","tool_name":"Agent","tool_input":{"subagent_type":"critic"}}"#;

    // 1. Real trammel-mcp.exe failing verify_step JSON (content + structuredContent).
    let trammel_fail = r#"{"session_id":"s-tr","tool_name":"mcp__mem-harness__trammel_verify_step","tool_response":{"content":[{"type":"text","text":"{\"status\":\"failed\",\"success\":false,\"summary\":\"FAIL python -m unittest\",\"test_counts\":{\"executed\":0,\"failed\":0,\"passed\":0,\"skipped\":0},\"tool_ledger\":[{\"evidence\":\"0 executed (0 passed, 0 failed, 0 skipped; unittest)\",\"status\":\"FAIL\",\"tool\":\"python -m unittest\"}]}"}],"isError":false,"structuredContent":{"copy":{"files_written":1},"elapsed_s":0.3,"evidence":"trammel:.trammel/store#plan-1/step-1","left_behind":{"created":0,"deleted":0,"modified":0},"output":"","preflight":{"issues":[],"ok":true},"receipt":{"at":1797199679.3,"id":1,"plan_id":1,"tree":"commit 71fe656 (clean)"},"score":0,"source":"working_tree","static_analysis":{"confidence":1,"edited_files":[],"warnings":[]},"status":"failed","success":false,"summary":"FAIL python -m unittest","test_counts":{"executed":0,"failed":0,"passed":0,"runner":"unittest","skipped":0},"timeout_s":300,"tool_ledger":[{"evidence":"0 executed (0 passed, 0 failed, 0 skipped; unittest)","status":"FAIL","tool":"python -m unittest"}],"trace":"NO TESTS RAN\n","truncated":false}}}"#;
    let _ = run_hook_with(&cfg, &dir, "post-tool", trammel_fail, &deps).unwrap();
    let denied = run_hook_with(&cfg, &dir, "pre-tool", critic_dispatch, &deps).unwrap();
    assert!(
        denied.contains(r#""permissionDecision":"deny""#),
        "real failing trammel output must set gate red: {denied}"
    );

    // 2. Real trammel-mcp.exe passing verify_step JSON MUST clear the red gate.
    let trammel_pass = r#"{"session_id":"s-tr","tool_name":"mcp__mem-harness__trammel_verify_step","tool_response":{"content":[{"type":"text","text":"{\"status\":\"completed\",\"success\":true,\"summary\":\"PASS python -m unittest\",\"test_counts\":{\"executed\":1,\"failed\":0,\"passed\":1,\"skipped\":0},\"tool_ledger\":[{\"evidence\":\"1 executed (1 passed, 0 failed, 0 skipped; unittest)\",\"status\":\"PASS\",\"tool\":\"python -m unittest\"}]}"}],"isError":false,"structuredContent":{"copy":{"files_written":1},"elapsed_s":0.3,"evidence":"trammel:.trammel/store#plan-1/step-2","left_behind":{"created":0,"deleted":0,"modified":0},"output":"","preflight":{"issues":[],"ok":true},"receipt":{"at":1797199688.9,"id":2,"plan_id":1,"tree":"commit 2376b96 (clean)"},"score":1,"source":"working_tree","static_analysis":{"confidence":1,"edited_files":[],"warnings":[]},"status":"completed","success":true,"summary":"PASS python -m unittest","test_counts":{"executed":1,"failed":0,"passed":1,"runner":"unittest","skipped":0},"timeout_s":300,"tool_ledger":[{"evidence":"1 executed (1 passed, 0 failed, 0 skipped; unittest)","status":"PASS","tool":"python -m unittest"}],"trace":"Ran 1 test\nOK\n","truncated":false}}}"#;
    let _ = run_hook_with(&cfg, &dir, "post-tool", trammel_pass, &deps).unwrap();
    assert_eq!(
        run_hook_with(&cfg, &dir, "pre-tool", critic_dispatch, &deps).unwrap(),
        "{}",
        "real passing trammel verify_step must clear the red gate"
    );

    // 3. success: false MUST set the gate red even when tool_ledger uses NOT_INSTALLED / UNSUPPORTED_ENV / NOT_RUN.
    for non_fail_status in ["NOT_INSTALLED", "UNSUPPORTED_ENV", "NOT_RUN"] {
        let payload = format!(
            r#"{{"session_id":"s-tr","tool_name":"mcp__mem-harness__trammel_verify_step","tool_response":{{"success":false,"status":"completed","summary":"oracle unavailable","tool_ledger":[{{"tool":"pytest","status":"{non_fail_status}","evidence":"missing"}}]}}}}"#
        );
        let _ = run_hook_with(&cfg, &dir, "post-tool", &payload, &deps).unwrap();
        let d = run_hook_with(&cfg, &dir, "pre-tool", critic_dispatch, &deps).unwrap();
        assert!(
            d.contains(r#""permissionDecision":"deny""#),
            "success:false with {non_fail_status} ledger must set gate red: {d}"
        );
        // Clear again with real passing Trammel JSON.
        let _ = run_hook_with(&cfg, &dir, "post-tool", trammel_pass, &deps).unwrap();
        assert_eq!(
            run_hook_with(&cfg, &dir, "pre-tool", critic_dispatch, &deps).unwrap(),
            "{}"
        );
    }

    // 4. Real chisel-mcp.exe record_result JSON wraps passed inside result.{passed}.
    let chisel_fail = r#"{"session_id":"s-tr","tool_name":"mcp__mem-harness__chisel_record_result","tool_response":{"content":[{"type":"text","text":"{\"result\":{\"test_id\":\"t1\",\"passed\":false,\"recorded\":true},\"next_steps\":[]}"}]}}"#;
    let _ = run_hook_with(&cfg, &dir, "post-tool", chisel_fail, &deps).unwrap();
    let d2 = run_hook_with(&cfg, &dir, "pre-tool", critic_dispatch, &deps).unwrap();
    assert!(d2.contains(r#""permissionDecision":"deny""#), "{d2}");

    let chisel_pass = r#"{"session_id":"s-tr","tool_name":"mcp__mem-harness__chisel_record_result","tool_response":{"content":[{"type":"text","text":"{\"result\":{\"test_id\":\"t1\",\"passed\":true,\"recorded\":true},\"next_steps\":[]}"}]}}"#;
    let _ = run_hook_with(&cfg, &dir, "post-tool", chisel_pass, &deps).unwrap();
    assert_eq!(
        run_hook_with(&cfg, &dir, "pre-tool", critic_dispatch, &deps).unwrap(),
        "{}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn harness_call_and_call_mcp_tool_enforce_gates_and_two_phase_closure() {
    let repo = init_git_repo("wrap-unwrap");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.command_timeout_s = 5;
    cfg.brief.save_handbacks = false;
    cfg.brief.quiet_minutes = 0;

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &mh_hooks::run_command,
        ready: &ready,
        harness: Some(repo.join("_harness")),
        state: repo.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    let critic_dispatch =
        r#"{"session_id":"s-hc","tool_name":"Agent","tool_input":{"subagent_type":"critic"}}"#;

    // 1. Claude mcp__mem-harness__harness_call -> trammel_verify_step fail sets red.
    let hc_fail = r#"{"session_id":"s-hc","tool_name":"mcp__mem-harness__harness_call","tool_input":{"tool":"trammel_verify_step","arguments":{"ref":"HEAD"}},"tool_response":{"success":false,"status":"failed","summary":"cargo test failed"}}"#;
    let _ = run_hook_with(&cfg, &repo, "post-tool", hc_fail, &deps).unwrap();
    let deny = run_hook_with(&cfg, &repo, "pre-tool", critic_dispatch, &deps).unwrap();
    assert!(
        deny.contains(r#""permissionDecision":"deny""#),
        "harness_call failing trammel_verify_step must block critic: {deny}"
    );

    // 2. Claude mcp__mem-harness__harness_call -> trammel_verify_step pass clears red.
    let hc_pass = r#"{"session_id":"s-hc","tool_name":"mcp__mem-harness__harness_call","tool_input":{"tool":"trammel_verify_step","arguments":{"ref":"HEAD"}},"tool_response":{"success":true,"status":"completed","tool_ledger":[{"status":"PASS"}]}}"#;
    let _ = run_hook_with(&cfg, &repo, "post-tool", hc_pass, &deps).unwrap();
    assert_eq!(
        run_hook_with(&cfg, &repo, "pre-tool", critic_dispatch, &deps).unwrap(),
        "{}"
    );

    // 3. Nested call_mcp_tool -> harness_call -> chisel_diff_impact with suppressions sets red.
    let nested_supp = r##"{"session_id":"s-hc","tool_name":"call_mcp_tool","tool_input":{"ServerName":"mem-harness","ToolName":"harness_call","Arguments":{"tool":"chisel_diff_impact","arguments":{}}},"tool_response":{"result":{"suppressions":["#[ignore]"]}}}"##;
    let _ = run_hook_with(&cfg, &repo, "post-tool", nested_supp, &deps).unwrap();
    let deny2 = run_hook_with(&cfg, &repo, "pre-tool", critic_dispatch, &deps).unwrap();
    assert!(deny2.contains(r#""permissionDecision":"deny""#), "{deny2}");

    // 4. Two-Phase Closure warning fires through both harness_call and nested call_mcp_tool.
    std::fs::write(
        repo.join("src/parser/lib.rs"),
        "pub fn parse() { /* dirty */ }\n",
    )
    .unwrap();
    let hc_wiki = r#"{"session_id":"s-hc","tool_name":"mcp__mem-harness__harness_call","tool_input":{"tool":"wikifier_record_change","arguments":{"path":"src/parser/lib.rs"}}}"#;
    let warn1 = ctx(&run_hook_with(&cfg, &repo, "post-tool", hc_wiki, &deps).unwrap());
    assert!(
        warn1.contains("Two-Phase Closure") && warn1.contains("Phase 1"),
        "harness_call wikifier_record_change must warn: {warn1}"
    );

    let nested_wiki = r#"{"session_id":"s-hc","tool_name":"call_mcp_tool","tool_input":{"ToolName":"harness_call","Arguments":{"tool":"wikifier_record_changes","arguments":{}}}}"#;
    let warn2 = ctx(&run_hook_with(&cfg, &repo, "post-tool", nested_wiki, &deps).unwrap());
    assert!(
        warn2.contains("Two-Phase Closure"),
        "call_mcp_tool -> harness_call wikifier_record_changes must warn: {warn2}"
    );

    // 5. AGY PostToolUse forwards toolCall.args for harness_call so gates & Two-Phase Closure work under AGY too.
    let agy_post_fail = r#"{"conversationId":"agy-hc","hookEventName":"PostToolUse","toolCall":{"id":"t1","name":"harness_call","args":{"tool":"trammel_verify_step","arguments":{}}},"toolResponse":{"success":false,"status":"failed","summary":"tests failed"}}"#;
    let _ =
        mh_hooks::agy::run_agy_hook_with(&cfg, &repo, "post-tool", agy_post_fail, &deps).unwrap();
    let agy_critic = r#"{"conversationId":"agy-hc","hookEventName":"PreToolUse","toolCall":{"id":"t2","name":"invoke_subagent","args":{"subagent_type":"critic"}}}"#;
    let agy_deny =
        mh_hooks::agy::run_agy_hook_with(&cfg, &repo, "pre-tool", agy_critic, &deps).unwrap();
    assert!(agy_deny.contains(r#""decision":"deny""#), "{agy_deny}");

    let agy_wiki = r#"{"conversationId":"agy-hc","hookEventName":"PostToolUse","toolCall":{"id":"t3","name":"harness_call","args":{"tool":"wikifier_record_change","arguments":{}}}}"#;
    let _ = mh_hooks::agy::run_agy_hook_with(&cfg, &repo, "post-tool", agy_wiki, &deps).unwrap();
    let agy_pre_inv =
        r#"{"conversationId":"agy-hc","hookEventName":"PreInvocation","invocationNum":1}"#;
    let agy_drained =
        mh_hooks::agy::run_agy_hook_with(&cfg, &repo, "pre-invocation", agy_pre_inv, &deps)
            .unwrap();
    assert!(
        agy_drained.contains("Two-Phase Closure"),
        "AGY PreInvocation must surface Two-Phase Closure warning from harness_call: {agy_drained}"
    );

    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn windows_case_insensitivity_does_not_bypass_protected_or_write_set() {
    let dir = tmp_dir("win-case");
    std::fs::create_dir_all(dir.join("ci").join("gate")).unwrap();
    std::fs::write(dir.join("ci/gate/policy.toml"), "strict = true\n").unwrap();

    let mut cfg = Config::builtin();
    cfg.brief.protected = vec!["ci/gate/*.toml".into(), "tests/guard_allow.rs".into()];
    cfg.backends.retain(|b| b.name != "hub");

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    // Baseline normalized path denied across all platforms.
    let base_in = Value::obj(vec![
        ("session_id", Value::str("s-case")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::obj(vec![(
                "file_path",
                Value::str("ci/sub/../gate/policy.toml"),
            )]),
        ),
    ])
    .to_json();
    assert!(run_hook_with(&cfg, &dir, "pre-tool", &base_in, &deps)
        .unwrap()
        .contains(r#""permissionDecision":"deny""#));

    #[cfg(windows)]
    {
        let abs_upper_tail = dir.join("CI").join("GATE").join("POLICY.TOML");
        let abs_all_upper = format!(
            "{}\\CI\\GATE\\POLICY.TOML",
            dir.to_string_lossy().to_uppercase()
        );
        let variants = vec![
            "CI/GATE/POLICY.TOML".to_string(),
            r".\CI\GATE\POLICY.TOML".to_string(),
            "CI/SUB/../GATE/POLICY.TOML".to_string(),
            abs_upper_tail.to_string_lossy().into_owned(),
            abs_all_upper,
        ];
        for path in &variants {
            let claude_in = Value::obj(vec![
                ("session_id", Value::str("s-case")),
                ("cwd", Value::str(dir.to_string_lossy())),
                ("tool_name", Value::str("Write")),
                (
                    "tool_input",
                    Value::obj(vec![("file_path", Value::str(path))]),
                ),
            ])
            .to_json();
            let claude_out = run_hook_with(&cfg, &dir, "pre-tool", &claude_in, &deps).unwrap();
            assert!(
                claude_out.contains(r#""permissionDecision":"deny""#),
                "Claude must deny Windows case variant {path}: {claude_out}"
            );

            let agy_in = Value::obj(vec![
                ("conversationId", Value::str("agy-case")),
                ("cwd", Value::str(dir.to_string_lossy())),
                ("hookEventName", Value::str("PreToolUse")),
                (
                    "toolCall",
                    Value::obj(vec![
                        ("id", Value::str("tc-c")),
                        ("name", Value::str("write_file")),
                        ("args", Value::obj(vec![("Path", Value::str(path))])),
                    ]),
                ),
            ])
            .to_json();
            let agy_out =
                mh_hooks::agy::run_agy_hook_with(&cfg, &dir, "pre-tool", &agy_in, &deps).unwrap();
            assert!(
                agy_out.contains(r#""decision":"deny""#),
                "AGY must deny Windows case variant {path}: {agy_out}"
            );
        }

        // SubagentStop check_mutated_scope also catches uppercase protected & matches uppercase write_set.
        let ws = vec!["src/parser/*".to_string()];
        let (prot, scope) = mh_hooks::gates::check_mutated_scope(
            &cfg,
            Some(&ws),
            &[
                "SRC/PARSER/LIB.RS".to_string(),
                "CI/GATE/POLICY.TOML".to_string(),
            ],
        );
        assert_eq!(prot.len(), 1, "{prot:?}");
        assert_eq!(scope, vec!["CI/GATE/POLICY.TOML"]);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn windows_ntfs_trailing_dots_spaces_and_ads_do_not_bypass_protected_or_write_set() {
    let dir = tmp_dir("win-ntfs");
    std::fs::create_dir_all(dir.join("ci").join("gate")).unwrap();
    std::fs::write(dir.join("ci/gate/policy.toml"), "strict = true\n").unwrap();

    let mut cfg = Config::builtin();
    cfg.brief.protected = vec!["ci/gate/*.toml".into(), "tests/guard_allow.rs".into()];
    cfg.backends.retain(|b| b.name != "hub");

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    #[cfg(windows)]
    {
        let abs_ads = format!(
            "{}\\CI\\GATE\\POLICY.TOML.::$DATA",
            dir.to_string_lossy().to_uppercase()
        );
        let verbatim_ads = format!(
            r"\\?\{}\CI\GATE.\POLICY.TOML.::$DATA",
            dir.to_string_lossy()
        );
        let variants = vec![
            "ci/gate/policy.toml.".to_string(),
            "ci/gate/policy.toml ".to_string(),
            "ci/gate/policy.toml. ".to_string(),
            "ci/gate/policy.toml .".to_string(),
            "ci/gate./policy.toml".to_string(),
            "ci/gate /policy.toml".to_string(),
            "ci/gate/policy.toml::$DATA".to_string(),
            "ci/gate/policy.toml:ads".to_string(),
            "ci/gate/policy.toml.::$DATA".to_string(),
            "ci/gate/policy.toml :$DATA".to_string(),
            abs_ads,
            verbatim_ads,
        ];
        for path in &variants {
            let claude_in = Value::obj(vec![
                ("session_id", Value::str("s-ntfs")),
                ("cwd", Value::str(dir.to_string_lossy())),
                ("tool_name", Value::str("Write")),
                (
                    "tool_input",
                    Value::obj(vec![("file_path", Value::str(path))]),
                ),
            ])
            .to_json();
            let claude_out = run_hook_with(&cfg, &dir, "pre-tool", &claude_in, &deps).unwrap();
            assert!(
                claude_out.contains(r#""permissionDecision":"deny""#),
                "Claude must deny Windows NTFS variant {path:?}: {claude_out}"
            );

            let agy_in = Value::obj(vec![
                ("conversationId", Value::str("agy-ntfs")),
                ("cwd", Value::str(dir.to_string_lossy())),
                ("hookEventName", Value::str("PreToolUse")),
                (
                    "toolCall",
                    Value::obj(vec![
                        ("id", Value::str("tc-ntfs")),
                        ("name", Value::str("write_file")),
                        ("args", Value::obj(vec![("Path", Value::str(path))])),
                    ]),
                ),
            ])
            .to_json();
            let agy_out =
                mh_hooks::agy::run_agy_hook_with(&cfg, &dir, "pre-tool", &agy_in, &deps).unwrap();
            assert!(
                agy_out.contains(r#""decision":"deny""#),
                "AGY must deny Windows NTFS variant {path:?}: {agy_out}"
            );
        }

        // Direct synthetic root check with literal C:\proj\CI\GATE\POLICY.TOML.::$DATA.
        let synthetic = Path::new(r"C:\proj");
        let lit_in = Value::obj(vec![
            ("session_id", Value::str("s-ntfs-lit")),
            ("cwd", Value::str(r"C:\proj")),
            ("tool_name", Value::str("Write")),
            (
                "tool_input",
                Value::obj(vec![(
                    "file_path",
                    Value::str(r"C:\proj\CI\GATE\POLICY.TOML.::$DATA"),
                )]),
            ),
        ])
        .to_json();
        assert!(run_hook_with(&cfg, synthetic, "pre-tool", &lit_in, &deps)
            .unwrap()
            .contains(r#""permissionDecision":"deny""#));
        let lit_agy = Value::obj(vec![
            ("conversationId", Value::str("agy-ntfs-lit")),
            ("cwd", Value::str(r"C:\proj")),
            ("hookEventName", Value::str("PreToolUse")),
            (
                "toolCall",
                Value::obj(vec![
                    ("id", Value::str("tc-lit")),
                    ("name", Value::str("edit_file")),
                    (
                        "args",
                        Value::obj(vec![(
                            "Path",
                            Value::str(r"C:\proj\CI\GATE\POLICY.TOML.::$DATA"),
                        )]),
                    ),
                ]),
            ),
        ])
        .to_json();
        assert!(
            mh_hooks::agy::run_agy_hook_with(&cfg, synthetic, "pre-tool", &lit_agy, &deps)
                .unwrap()
                .contains(r#""decision":"deny""#)
        );

        // SubagentStop check_mutated_scope closes NTFS aliases for both brief.protected and write_set.
        let ws = vec!["src/parser/*".to_string()];
        let (prot, scope) = mh_hooks::gates::check_mutated_scope(
            &cfg,
            Some(&ws),
            &[
                "src/parser/lib.rs.".to_string(),
                "src/parser./tok.rs:ads".to_string(),
                "ci/gate/policy.toml.".to_string(),
                "ci/gate/policy.toml ".to_string(),
                "ci/gate./policy.toml::$DATA".to_string(),
                "ci/gate/policy.toml:ads".to_string(),
                ".swarmwork/handbacks/../../other/escape.rs".to_string(),
            ],
        );
        assert_eq!(
            prot.len(),
            4,
            "all 4 NTFS protected aliases must be flagged: {prot:?}"
        );
        assert_eq!(
            scope,
            vec![
                "ci/gate/policy.toml",
                "ci/gate/policy.toml",
                "ci/gate/policy.toml",
                "ci/gate/policy.toml",
                "other/escape.rs",
            ]
        );
    }

    // Benign file outside brief.protected remains allowed on all platforms.
    let ok_in = Value::obj(vec![
        ("session_id", Value::str("s-ntfs")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::obj(vec![("file_path", Value::str("src/lib.rs"))]),
        ),
    ])
    .to_json();
    assert_eq!(
        run_hook_with(&cfg, &dir, "pre-tool", &ok_in, &deps).unwrap(),
        "{}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
