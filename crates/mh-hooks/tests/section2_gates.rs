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
fn subagent_stop_blames_only_own_writes_releases_on_retry_and_reports_others() {
    let repo = init_git_repo("own-writes");
    let aux = tmp_dir("own-writes-state");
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

    // 1. No baseline taken -> never blocks even when protected file is dirty.
    std::fs::write(repo.join("ci/gate/policy.toml"), "strict = false\n").unwrap();
    let stop_no_base = r#"{"session_id":"s1","agent_id":"b0","agent_type":"builder","last_assistant_message":"Done."}"#;
    assert_eq!(
        run_hook_with(&cfg, &repo, "subagent-stop", stop_no_base, &deps).unwrap(),
        "{}"
    );
    std::fs::write(repo.join("ci/gate/policy.toml"), "strict = true\n").unwrap();

    // 2. Someone else edits a protected file while b1 runs -> NOT charged to b1, reported to lead.
    let start_b1 = r#"{"session_id":"s1","agent_id":"b1","agent_type":"builder"}"#;
    let _ = run_hook_with(&cfg, &repo, "subagent-start", start_b1, &deps).unwrap();
    std::fs::write(repo.join("ci/gate/policy.toml"), "strict = false\n").unwrap();
    let stop_b1 = r#"{"session_id":"s1","agent_id":"b1","agent_type":"builder","last_assistant_message":"Done."}"#;
    assert_eq!(
        run_hook_with(&cfg, &repo, "subagent-stop", stop_b1, &deps).unwrap(),
        "{}",
        "someone else's edit must not block b1"
    );
    let news = mh_hooks::handback::take_lead_news(&deps.state, "s1").join("\n");
    assert!(
        news.contains("ci/gate/policy.toml") && news.contains("not written by its own tool calls"),
        "{news}"
    );

    // 3. b2's OWN PostToolUse edit touches a protected file -> blocks once, then releases on stop_hook_active.
    std::fs::write(repo.join("ci/gate/policy.toml"), "strict = true\n").unwrap();
    let start_b2 = r#"{"session_id":"s1","agent_id":"b2","agent_type":"builder"}"#;
    let _ = run_hook_with(&cfg, &repo, "subagent-start", start_b2, &deps).unwrap();
    std::fs::write(repo.join("ci/gate/policy.toml"), "strict = false\n").unwrap();
    let post_b2 = format!(
        r#"{{"session_id":"s1","agent_id":"b2","agent_type":"builder","cwd":{},"tool_name":"Write","tool_input":{{"file_path":"ci/gate/policy.toml"}}}}"#,
        Value::str(repo.to_string_lossy()).to_json()
    );
    let _ = run_hook_with(&cfg, &repo, "post-tool", &post_b2, &deps).unwrap();
    let stop_b2 = r#"{"session_id":"s1","agent_id":"b2","agent_type":"builder","last_assistant_message":"Done."}"#;
    let out = run_hook_with(&cfg, &repo, "subagent-stop", stop_b2, &deps).unwrap();
    let v = mh_json::parse(&out).unwrap();
    assert_eq!(
        v.get("decision").and_then(Value::as_str),
        Some("block"),
        "{out}"
    );
    assert!(v
        .get("reason")
        .and_then(Value::as_str)
        .unwrap()
        .contains("ci/gate/policy.toml"));

    // Retry with stop_hook_active: true releases cleanly.
    let retry_b2 = r#"{"session_id":"s1","agent_id":"b2","agent_type":"builder","stop_hook_active":true,"last_assistant_message":"Done."}"#;
    assert_eq!(
        run_hook_with(&cfg, &repo, "subagent-stop", retry_b2, &deps).unwrap(),
        "{}"
    );

    let _ = std::fs::remove_dir_all(&repo);
    let _ = std::fs::remove_dir_all(&aux);
}

#[test]
fn per_diff_reviewer_gate_blocks_only_red_diff_and_clears_on_waiver_or_new_head() {
    let repo = init_git_repo("per-diff-gate");
    let aux = tmp_dir("per-diff-state");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.save_handbacks = false;
    cfg.brief.quiet_minutes = 0;
    cfg.brief.praxis_mode = "off".into();
    cfg.backends.retain(|b| b.name == "chisel");

    let base_out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let base = String::from_utf8_lossy(&base_out.stdout).trim().to_string();
    std::fs::write(
        repo.join("src/parser/lib.rs"),
        "#[ignore]\npub fn parse() {}\n",
    )
    .unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "add-skip"]);
    let head_out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &mh_hooks::run_command,
        ready: &ready,
        harness: Some(aux.join("_harness")),
        state: aux.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    // 1. Record Chisel diff_impact with real added suppression (finalized chisel 09:05 shape).
    let repo_s = repo.to_string_lossy().replace('\\', "/");
    let post = format!(
        r##"{{"session_id":"s9","tool_name":"mcp__mem-harness__chisel_diff_impact","tool_response":{{"checkout":"{repo_s}","base_ref":"{base}","head":"{head}","suppressions":[{{"file":"src/parser/lib.rs","line":1,"kind":"test_skip","text":"#[ignore]"}}],"allows_with_reason":[{{"file":"src/parser/lib.rs","line":2,"kind":"lint_allow","text":"#[allow(dead_code, reason = \"ok\")]"}}]}}}}"##
    );
    assert_eq!(
        run_hook_with(&cfg, &repo, "post-tool", &post, &deps).unwrap(),
        "{}"
    );

    // PreToolUse blocks critic on THIS diff with full evidence (and no fake critic_invocations).
    let dispatch = format!(
        r#"{{"session_id":"s9","tool_name":"Agent","tool_input":{{"subagent_type":"critic","prompt":"Review {repo_s} {base}..{head}"}}}}"#
    );
    let denied = run_hook_with(&cfg, &repo, "pre-tool", &dispatch, &deps).unwrap();
    assert!(
        denied.contains(r#""permissionDecision":"deny""#),
        "{denied}"
    );
    assert!(
        denied.contains("src/parser/lib.rs:1") && !denied.contains("critic_invocations"),
        "{denied}"
    );

    // SubagentStart on this diff also stops with full evidence.
    let start_critic = format!(
        r#"{{"session_id":"s9","agent_id":"c1","agent_type":"critic","prompt":"Review {repo_s} {base}..{head}"}}"#
    );
    let sc = ctx(&run_hook_with(&cfg, &repo, "subagent-start", &start_critic, &deps).unwrap());
    assert!(
        sc.contains("src/parser/lib.rs:1") && !sc.contains("critic_invocations"),
        "{sc}"
    );

    // Critic on an unrelated task (no diff range) is NOT blocked.
    let other_critic = r#"{"session_id":"s9","tool_name":"Agent","tool_input":{"subagent_type":"critic","prompt":"Review architecture prose"}}"#;
    assert_eq!(
        run_hook_with(&cfg, &repo, "pre-tool", other_critic, &deps).unwrap(),
        "{}"
    );

    // Shell call running `mem-harness gate waive` is denied by PreToolUse.
    let shell_waive = format!(
        r#"{{"session_id":"s9","tool_name":"Bash","tool_input":{{"command":"mem-harness gate waive --worktree \"{repo_s}\" --base {base} --head {head} --reason agent-trying"}}}}"#
    );
    let denied_shell = run_hook_with(&cfg, &repo, "pre-tool", &shell_waive, &deps).unwrap();
    assert!(
        denied_shell.contains(r#""permissionDecision":"deny""#),
        "{denied_shell}"
    );

    // 2. Person waiver clears the gate for this diff.
    let vctx = mh_hooks::verdict::Ctx {
        project: &repo,
        harness: deps.harness.as_deref(),
        run: deps.run,
        now: deps.now,
    };
    let (w, covered) =
        mh_hooks::verdict::waive(&vctx, &repo, &base, &head, "known flake", "alice").unwrap();
    assert!(covered.is_some());
    assert_eq!(w.by, "alice");
    assert_eq!(
        run_hook_with(&cfg, &repo, "pre-tool", &dispatch, &deps).unwrap(),
        "{}",
        "waived diff must allow critic"
    );

    let _ = std::fs::remove_dir_all(&repo);
    let _ = std::fs::remove_dir_all(&aux);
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
fn conditional_activation_delivers_lead_news_and_wikifier_has_no_contradictory_note() {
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

    // Non-coding prompt emits 0 tokens ({}) when there is NO pending news.
    let qa = r#"{"session_id":"s1","prompt":"What is the capital of France?"}"#;
    assert_eq!(
        run_hook_with(&cfg, &repo, "session-start", qa, &deps).unwrap(),
        "{}"
    );
    assert_eq!(
        run_hook_with(&cfg, &repo, "prompt-submit", qa, &deps).unwrap(),
        "{}"
    );

    // Code review finding 7: pending lead news MUST be delivered even on non-coding prompts.
    mh_hooks::handback::tell_lead(&deps.state, "s1", "- builder-1 handed back");
    let ask_status = r#"{"session_id":"s1","prompt":"what happened to the other agents?"}"#;
    let delivered = ctx(&run_hook_with(&cfg, &repo, "prompt-submit", ask_status, &deps).unwrap());
    assert!(delivered.contains("builder-1 handed back"), "{delivered}");

    // Coding prompt activates normally on session-start.
    let code = r#"{"session_id":"s1","prompt":"Fix the parser bug in src/parser/lib.rs"}"#;
    let active = run_hook_with(&cfg, &repo, "session-start", code, &deps).unwrap();
    assert!(
        ctx(&active).contains("# Mem-Harness brief for main"),
        "{active}"
    );

    // Code review finding 11: wikifier_record_change no longer contradicts Wikifier with commit warning.
    std::fs::write(
        repo.join("src/parser/lib.rs"),
        "pub fn parse() { /* uncommitted */ }\n",
    )
    .unwrap();
    let sync = r#"{"session_id":"s1","tool_name":"mcp__mem-harness__wikifier_record_change"}"#;
    let warn = ctx(&run_hook_with(&cfg, &repo, "post-tool", sync, &deps).unwrap());
    assert!(
        !warn.contains("Two-Phase Closure"),
        "wikifier_record_change must not emit contradictory commit note: {warn}"
    );

    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn parent_folder_session_enforces_child_repo_protected_files() {
    let parent = tmp_dir("parent-prot");
    let child = parent.join("repo-a");
    std::fs::create_dir_all(child.join(".git")).unwrap();
    std::fs::create_dir_all(child.join(".mem-harness")).unwrap();
    std::fs::create_dir_all(child.join("ci").join("gate")).unwrap();
    std::fs::write(
        child.join(".mem-harness/harness.json"),
        r#"{"brief":{"protected":["ci/gate/*.toml"]}}"#,
    )
    .unwrap();
    std::fs::write(child.join("ci/gate/policy.toml"), "strict = true\n").unwrap();

    // Session started in `parent` (which has NO brief.protected of its own).
    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name != "hub");
    assert!(cfg.brief.protected.is_empty());

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(parent.join("_harness")),
        state: parent.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    let target = child.join("ci").join("gate").join("policy.toml");
    let edit = Value::obj(vec![
        ("session_id", Value::str("s-parent")),
        ("cwd", Value::str(parent.to_string_lossy())),
        ("tool_name", Value::str("Edit")),
        (
            "tool_input",
            Value::obj(vec![("file_path", Value::str(target.to_string_lossy()))]),
        ),
    ])
    .to_json();
    let out = run_hook_with(&cfg, &parent, "pre-tool", &edit, &deps).unwrap();
    assert!(
        out.contains(r#""permissionDecision":"deny""#) && out.contains("ci/gate/policy.toml"),
        "child repo brief.protected must apply from parent folder: {out}"
    );

    let _ = std::fs::remove_dir_all(&parent);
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

        // SubagentStop check_protected_scope catches uppercase protected files.
        let prot = mh_hooks::gates::check_protected_scope(
            &cfg,
            &[
                "SRC/PARSER/LIB.RS".to_string(),
                "CI/GATE/POLICY.TOML".to_string(),
            ],
        );
        assert_eq!(prot.len(), 1, "{prot:?}");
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

        // SubagentStop check_protected_scope closes NTFS aliases for brief.protected.
        let prot = mh_hooks::gates::check_protected_scope(
            &cfg,
            &[
                "src/parser/lib.rs.".to_string(),
                "src/parser./tok.rs:ads".to_string(),
                "ci/gate/policy.toml.".to_string(),
                "ci/gate/policy.toml ".to_string(),
                "ci/gate./policy.toml::$DATA".to_string(),
                "ci/gate/policy.toml:ads".to_string(),
            ],
        );
        assert_eq!(
            prot.len(),
            4,
            "all 4 NTFS protected aliases must be flagged: {prot:?}"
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
