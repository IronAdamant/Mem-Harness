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
