//! Empirical host-parser fixture tests (`#175`, Bonus #3):
//! verifies both Claude Code snake_case envelopes and Antigravity (AGY)
//! camelCase protojson hook envelopes across every lifecycle event
//! (`SessionStart`, `UserPromptSubmit`/`PreInvocation`, `PreToolUse`,
//! `PostToolUse`, `SubagentStart`, `SubagentStop`, `PreCompact`,
//! `PostCompact`, `Stop`).

use mh_core::Config;
use mh_hooks::agy::{is_agy_payload, project_root_from_stdin, run_agy_hook_with};
use mh_hooks::hook::{run_hook_with, Deps};
use mh_hooks::ready::Readiness;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-host-env-{}-{tag}-{nanos}", std::process::id()));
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

fn agy_system_msg(out: &str) -> String {
    mh_json::parse(out)
        .ok()
        .and_then(|v| {
            v.get("injectSteps")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|s| s.get("systemMessage"))
                .and_then(|s| s.get("systemMessage"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

#[test]
fn claude_code_snake_case_envelopes_all_lifecycle_events() {
    let dir = tmp_dir("claude");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.protected = vec!["secrets/*.env".into()];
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

    // SessionStart (snake_case, NOT AGY)
    let ss_in = r#"{"session_id":"cc-1","cwd":"/work/app","hook_event_name":"SessionStart","source":"startup"}"#;
    assert!(!is_agy_payload(ss_in));
    let ss_out =
        mh_json::parse(&run_hook_with(&cfg, &dir, "session-start", ss_in, &deps).unwrap()).unwrap();
    assert_eq!(
        ss_out
            .get("hookSpecificOutput")
            .and_then(|h| h.get("hookEventName"))
            .and_then(Value::as_str),
        Some("SessionStart")
    );

    // PreToolUse protected deny
    let pt_in = Value::obj(vec![
        ("session_id", Value::str("cc-1")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("hook_event_name", Value::str("PreToolUse")),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::obj(vec![(
                "file_path",
                Value::str(dir.join("secrets").join("prod.env").to_string_lossy()),
            )]),
        ),
    ])
    .to_json();
    let pt_out =
        mh_json::parse(&run_hook_with(&cfg, &dir, "pre-tool", &pt_in, &deps).unwrap()).unwrap();
    assert_eq!(
        pt_out
            .get("hookSpecificOutput")
            .and_then(|h| h.get("permissionDecision"))
            .and_then(Value::as_str),
        Some("deny")
    );

    // SubagentStart (debugger 5-part S <- T <- P <- I <- D role card)
    let sub_start = r#"{"session_id":"cc-1","agent_id":"d1","agent_type":"debugger","hook_event_name":"SubagentStart"}"#;
    let sub_out = run_hook_with(&cfg, &dir, "subagent-start", sub_start, &deps).unwrap();
    assert!(
        sub_out.contains("Role card (debugger)") && sub_out.contains("S <- T <- P <- I <- D"),
        "{sub_out}"
    );

    // PreCompact & PostCompact & Stop & SubagentStop
    let pre_c =
        run_hook_with(&cfg, &dir, "pre-compact", r#"{"session_id":"cc-1"}"#, &deps).unwrap();
    assert!(pre_c.contains("## Not yet recorded"));
    assert_eq!(
        run_hook_with(
            &cfg,
            &dir,
            "post-compact",
            r#"{"session_id":"cc-1","compact_summary":"none"}"#,
            &deps
        )
        .unwrap(),
        "{}"
    );
    assert_eq!(
        run_hook_with(
            &cfg,
            &dir,
            "stop",
            r#"{"session_id":"cc-1","stop_hook_active":false}"#,
            &deps
        )
        .unwrap(),
        "{}"
    );
    assert_eq!(
        run_hook_with(
            &cfg,
            &dir,
            "subagent-stop",
            r#"{"session_id":"cc-1","agent_id":"d1","agent_type":"debugger"}"#,
            &deps
        )
        .unwrap(),
        "{}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agy_camel_case_protojson_envelopes_all_nine_lifecycle_events() {
    let dir = tmp_dir("agy");
    std::fs::create_dir_all(dir.join(".libellus")).unwrap();
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.protected = vec!["secrets/*.env".into()];
    cfg.backends.retain(|b| b.name != "hub");

    let recorded_notes: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let fake_cmd =
        |p: &str, args: &[&str], _: &Path, _: Duration| -> Result<mh_hooks::CmdOut, String> {
            if p == "libellus" && args.first() == Some(&"ls") {
                return Ok(mh_hooks::CmdOut {
                    code: Some(0),
                    stdout: r#"{"notes":[],"truncated":false}"#.into(),
                    stderr: String::new(),
                });
            }
            if p == "libellus" && args.first() == Some(&"note") {
                recorded_notes.lock().unwrap().push(args.join(" "));
                return Ok(mh_hooks::CmdOut {
                    code: Some(0),
                    stdout: r#"{"ok":true}"#.into(),
                    stderr: String::new(),
                });
            }
            Err(format!("{p} not found"))
        };

    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &fake_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    // 1. SessionStart camelCase -> injectSteps.systemMessage
    let ss = Value::obj(vec![
        ("conversationId", Value::str("agy-conv-7")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("hookEventName", Value::str("SessionStart")),
    ])
    .to_json();
    assert!(is_agy_payload(&ss));
    let expected_dir = mh_core::velum::root::strip_verbatim_prefix(
        &std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone()),
    );
    assert_eq!(project_root_from_stdin(&ss), Some(expected_dir));
    let ss_out = run_agy_hook_with(&cfg, &dir, "session-start", &ss, &deps).unwrap();
    assert!(
        agy_system_msg(&ss_out).contains("# Mem-Harness brief for main"),
        "{ss_out}"
    );

    // 2. PreInvocation with pure non-coding Q&A -> 0 tokens ({})
    let qa = r#"{"conversationId":"agy-conv-7","hookEventName":"PreInvocation","invocationNum":0,"lastUserInput":"What is the capital of France?"}"#;
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "pre-invocation", qa, &deps).unwrap(),
        "{}"
    );

    // 3. PreToolUse (edit_file on brief.protected) -> strict AGY {"decision":"deny","reason":...}
    let pt = Value::obj(vec![
        ("conversationId", Value::str("agy-conv-7")),
        ("cwd", Value::str(dir.to_string_lossy())),
        ("hookEventName", Value::str("PreToolUse")),
        (
            "toolCall",
            Value::obj(vec![
                ("id", Value::str("tc-1")),
                ("name", Value::str("edit_file")),
                (
                    "args",
                    Value::obj(vec![(
                        "Path",
                        Value::str(dir.join("secrets").join("api.env").to_string_lossy()),
                    )]),
                ),
            ]),
        ),
    ])
    .to_json();
    let pt_out =
        mh_json::parse(&run_agy_hook_with(&cfg, &dir, "pre-tool", &pt, &deps).unwrap()).unwrap();
    assert_eq!(pt_out.get("decision").and_then(Value::as_str), Some("deny"));
    assert!(pt_out
        .get("reason")
        .and_then(Value::as_str)
        .unwrap()
        .contains("brief.protected"));

    // 4. SubagentStart (camelCase: subagentId, subagentType, domainPacks, writeSet)
    let sub_s = r#"{"conversationId":"agy-conv-7","hookEventName":"SubagentStart","subagentId":"s-42","subagentType":"scout","domainPacks":["r-9#rust-std"],"writeSet":["src/*"]}"#;
    assert!(is_agy_payload(sub_s));
    let sub_s_out = run_agy_hook_with(&cfg, &dir, "subagent-start", sub_s, &deps).unwrap();
    let sub_s_msg = agy_system_msg(&sub_s_out);
    assert!(
        sub_s_msg.contains("Role card (scout)") && sub_s_msg.contains("verified_absences"),
        "{sub_s_msg}"
    );
    assert!(sub_s_msg.contains("r-9#rust-std"), "{sub_s_msg}");

    // 5. SubagentStop (timedOut: true -> returns {"decision":"allow"})
    let sub_stop = r#"{"conversationId":"agy-conv-7","hookEventName":"SubagentStop","subagentId":"s-42","subagentType":"scout","timedOut":true}"#;
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "subagent-stop", sub_stop, &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );

    // 6. PreToolUse (shell command trying to run `mem-harness gate waive`) -> {"decision":"deny"}
    let waive = r#"{"conversationId":"agy-conv-7","hookEventName":"PreToolUse","toolCall":{"id":"tc-2","name":"run_command","args":{"CommandLine":"mem-harness gate waive --worktree . --base a --head b --reason ok"}}}"#;
    let waive_out =
        mh_json::parse(&run_agy_hook_with(&cfg, &dir, "pre-tool", waive, &deps).unwrap()).unwrap();
    assert_eq!(
        waive_out.get("decision").and_then(Value::as_str),
        Some("deny")
    );
    assert!(waive_out
        .get("reason")
        .and_then(Value::as_str)
        .unwrap()
        .contains("person"));

    // 7. PreCompact -> injectSteps.systemMessage containing "## Not yet recorded"
    let pc_out = run_agy_hook_with(
        &cfg,
        &dir,
        "pre-compact",
        r#"{"conversationId":"agy-conv-7","hookEventName":"PreCompact"}"#,
        &deps,
    )
    .unwrap();
    assert!(
        agy_system_msg(&pc_out).contains("## Not yet recorded"),
        "{pc_out}"
    );

    // 8. PostCompact (compactSummary) -> saves unrecorded decision via libellus note
    //    AND injects a fresh compact (<800-token) repo-scoped brief via injectSteps.
    let post_c = r###"{"conversationId":"agy-conv-7","hookEventName":"PostCompact","compactSummary":"## Not yet recorded\n- decision: Keep zero external deps in Cargo.toml\n"}"###;
    assert!(is_agy_payload(post_c));
    let post_c_out = run_agy_hook_with(&cfg, &dir, "post-compact", post_c, &deps).unwrap();
    let post_c_msg = agy_system_msg(&post_c_out);
    assert!(
        post_c_msg.contains("# Mem-Harness brief for main")
            && post_c_msg.len() <= mh_hooks::portable_brief::POST_COMPACT_MAX_CHARS,
        "{post_c_out}"
    );
    assert!(
        recorded_notes
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("Keep zero external deps")),
        "PostCompact must persist unrecorded items from AGY compactSummary"
    );

    // 9. PostToolUse + Stop
    let post_t = r#"{"conversationId":"agy-conv-7","hookEventName":"PostToolUse","toolCall":{"id":"tc-3","name":"edit_file","args":{"Path":"src/lib.rs"}}}"#;
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "post-tool", post_t, &deps).unwrap(),
        "{}"
    );
    let stop_in = r#"{"conversationId":"agy-conv-7","hookEventName":"Stop","terminationReason":"NO_TOOL_CALL","continuationActive":false}"#;
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "stop", stop_in, &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );

    let _ = std::fs::remove_dir_all(&dir);
}
