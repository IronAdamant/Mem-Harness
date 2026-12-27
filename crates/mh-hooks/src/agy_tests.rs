use super::*;
use crate::ready::Readiness;
use std::time::Duration;

fn no_cmd(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
    Err(format!("{p} not found"))
}

fn no_feed(_: &str, _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
    Err("libellus not found".into())
}

#[test]
fn detects_agy_payload_and_extracts_project_root() {
    let base = std::env::temp_dir().join(format!("mh-agy-root-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let eng = base.join("work").join("engine");
    let ws = base.join("work").join("ws");
    std::fs::create_dir_all(&eng).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let s = Value::obj(vec![
        ("conversationId", Value::str("c-1")),
        ("cwd", Value::str(eng.to_string_lossy())),
        ("hookEventName", Value::str("SessionStart")),
    ])
    .to_json();
    assert!(is_agy_payload(&s));
    assert!(project_root_from_stdin(&s)
        .as_deref()
        .is_some_and(|p| p.ends_with(Path::new("work").join("engine"))));
    let fallback = Value::obj(vec![
        ("conversationId", Value::str("c-1")),
        (
            "workspacePaths",
            Value::Array(vec![Value::str(ws.to_string_lossy())]),
        ),
    ])
    .to_json();
    assert!(project_root_from_stdin(&fallback)
        .as_deref()
        .is_some_and(|p| p.ends_with(Path::new("work").join("ws"))));
    // Nonexistent paths must be rejected (C1-RT-6 / C1-CB-2).
    let missing = r#"{"conversationId":"c-1","cwd":"/nonexistent-mh-agy-root-xyz/engine"}"#;
    assert!(project_root_from_stdin(missing).is_none());
    let claude = r#"{"session_id":"s-1","tool_name":"Edit","tool_input":{"file_path":"a.rs"}}"#;
    assert!(!is_agy_payload(claude));

    // Bug 1: skip $HOME in `cwd` and pick the deepest git repo from `workspacePaths[]`.
    let repo_a = base.join("parent");
    let repo_b = repo_a.join("nested-repo");
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    std::fs::create_dir_all(repo_b.join(".git")).unwrap();
    let home_str = mh_core::project::home()
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\alice"))
        .to_string_lossy()
        .into_owned();
    let multi = Value::obj(vec![
        ("conversationId", Value::str("c-2")),
        ("cwd", Value::str(home_str.clone())),
        (
            "workspacePaths",
            Value::Array(vec![
                Value::str(home_str.clone()),
                Value::str(repo_a.to_string_lossy()),
                Value::str(repo_b.to_string_lossy()),
            ]),
        ),
    ])
    .to_json();
    let picked = project_root_from_stdin(&multi).expect("must pick deepest git repo");
    assert!(
        crate::verdict::same_path(&picked, &repo_b),
        "expected {}, got {}",
        repo_b.display(),
        picked.display()
    );
    // Only $HOME -> refused (None).
    let only_home = Value::obj(vec![
        ("conversationId", Value::str("c-3")),
        ("cwd", Value::str(home_str)),
    ])
    .to_json();
    assert!(project_root_from_stdin(&only_home).is_none());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn parses_agy_transcript_usage_and_turns() {
    let line = r#"{"step_index":39,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-11T20:36:01Z","model":"gemini-4-neon-high","input_tokens":6618,"cache_read_tokens":83764,"output_tokens":2953,"content":"I decided to keep zero deps.","tool_calls":[{"name":"edit_file","args":{"Path":"\"/work/AGENTS.md\""}},{"name":"run_command","args":{"CommandLine":"\"git commit -m ok\""}}]}"#;
    let u = parse_agy_usage(line).expect("usage parsed");
    assert_eq!(u.model, "gemini-4-neon-high");
    assert_eq!(u.context(), 6618 + 83764);
    assert_eq!(u.output, 2953);
    assert_eq!(u.key, "agy-2026-12-11T20:36:01Z-s39");

    let cfg = Config::builtin();
    let jsonl =
        format!("{{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"go\"}}\n{line}\n");
    let turn = crate::memory::last_turn(&jsonl, &cfg.brief);
    assert!(turn.started);
    assert!(turn.edited);
    assert!(turn.shell);
    assert!(turn.committed);
    assert_eq!(turn.paths, vec!["/work/AGENTS.md"]);
    assert_eq!(turn.last_text, "I decided to keep zero deps.");

    // Omitted input_tokens (proto3 zero-elision) still parses when cache_read_tokens > 0.
    let cached_only = r#"{"step_index":40,"type":"PLANNER_RESPONSE","created_at":"2026-12-11T20:37:00Z","model":"gemini-4-neon-high","cache_read_tokens":5000,"output_tokens":120}"#;
    let u2 = parse_agy_usage(cached_only).expect("cached-only usage parsed");
    assert_eq!(u2.context(), 5000);
    assert_eq!(u2.output, 120);

    // AGY single-underscore MCP names and harness_call both count as saves.
    let save_single = r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"mcp_mem-harness_libellus_note","args":{}}]}"#;
    let t_single = crate::memory::last_turn(
        &format!("{{\"step_index\":0,\"type\":\"USER_INPUT\"}}\n{save_single}\n"),
        &cfg.brief,
    );
    assert!(t_single.saved);

    let save_harness = r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"mcp_mem-harness_harness_call","args":{"tool":"\"relatum_new\""}}]}"#;
    let t_harness = crate::memory::last_turn(
        &format!("{{\"step_index\":0,\"type\":\"USER_INPUT\"}}\n{save_harness}\n"),
        &cfg.brief,
    );
    assert!(t_harness.saved);

    // Non-delimited suffix must not falsely match a save tool.
    let not_save = r#"{"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"xlibellus_note","args":{}}]}"#;
    let t_not = crate::memory::last_turn(
        &format!("{{\"step_index\":0,\"type\":\"USER_INPUT\"}}\n{not_save}\n"),
        &cfg.brief,
    );
    assert!(!t_not.saved);
}

#[test]
fn post_tool_queues_first_edit_hint_and_pre_invocation_drains_it() {
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    let dir = std::env::temp_dir().join(format!("mh-agy-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };
    let post_in = r#"{"conversationId":"conv-9","cwd":".","hookEventName":"PostToolUse","toolCall":{"id":"t1","name":"edit_file","args":{"Path":"src/lib.rs"}}}"#;
    let post_out = run_agy_hook_with(&cfg, &dir, "post-tool", post_in, &deps).unwrap();
    assert_eq!(post_out, "{}");

    let pre_in = r#"{"conversationId":"conv-9","cwd":".","hookEventName":"PreInvocation","invocationNum":1}"#;
    let pre_out = run_agy_hook_with(&cfg, &dir, "pre-invocation", pre_in, &deps).unwrap();
    let parsed = mh_json::parse(&pre_out).unwrap();
    let msg = parsed
        .get("injectSteps")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|s| s.get("systemMessage"))
        .and_then(|s| s.get("systemMessage"))
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(msg.contains("first edit"), "{pre_out}");

    let pre_out2 = run_agy_hook_with(&cfg, &dir, "pre-invocation", pre_in, &deps).unwrap();
    assert_eq!(pre_out2, "{}");

    let pre_tool_in = r#"{"conversationId":"conv-9","cwd":".","hookEventName":"PreToolUse","toolCall":{"id":"t2","name":"edit_file","args":{"Path":"src/lib.rs"}}}"#;
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "pre-tool", pre_tool_in, &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );

    let stop_cancel =
        r#"{"conversationId":"conv-9","cwd":".","terminationReason":"USER_CANCELED"}"#;
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "stop", stop_cancel, &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agy_matchers_cover_every_dispatch_and_mcp_gate_tool() {
    let dispatch: Vec<&str> = AGY_DISPATCH_MATCHER.split('|').collect();
    assert!(
        !dispatch.contains(&"Task"),
        "AGY_DISPATCH_MATCHER must omit Claude-only `Task` (C1-E2E-7): {AGY_DISPATCH_MATCHER}"
    );
    for tool in crate::gates::DISPATCH_TOOLS
        .iter()
        .copied()
        .filter(|t| *t != "Task")
    {
        assert!(
            dispatch.contains(&tool),
            "AGY_DISPATCH_MATCHER missing {tool}: {AGY_DISPATCH_MATCHER}"
        );
    }
    for tool in [
        "trammel_verify_step",
        "chisel_record_result",
        "chisel_diff_impact",
        "wikifier_record_changes?",
        "harness_call",
        "call_mcp_tool",
    ] {
        assert!(
            AGY_POST_TOOL_MATCHER.contains(tool),
            "AGY_POST_TOOL_MATCHER missing {tool}: {AGY_POST_TOOL_MATCHER}"
        );
    }
    for tool in ["run_command", "run_workflow", "manage_task"] {
        assert!(
            AGY_GATE_MATCHER.split('|').any(|t| t == tool),
            "AGY_GATE_MATCHER missing {tool}: {AGY_GATE_MATCHER}"
        );
    }
}

#[test]
fn pre_invocation_non_coding_prompt_delivers_pending_lead_news_and_blocks_subagent_measure() {
    let dir = std::env::temp_dir().join(format!("mh-agy-lead-news-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config::builtin();
    let no_cmd = |_: &str, _: &[&str], _: &Path, _: std::time::Duration| -> Result<_, String> {
        Err("no".into())
    };
    let ready = |_: &Config, _: &Path| Vec::new();
    let no_feed = |_: &str, _: &Path, _: std::time::Duration| Err("no".into());
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };
    crate::handback::tell_lead(&deps.state, "conv-news", "- builder-1 handed back");
    let qa = r#"{"conversationId":"conv-news","cwd":".","hookEventName":"PreInvocation","invocationNum":0,"lastUserInput":"what happened to the other agents?"}"#;
    let out = run_agy_hook_with(&cfg, &dir, "pre-invocation", qa, &deps).unwrap();
    assert!(
        out.contains("builder-1 handed back"),
        "AGY PreInvocation must deliver pending lead news on non-coding prompts: {out}"
    );
    // Sub-agent calling harness_measure or shell mem-harness measure must be denied.
    let sub_measure = r#"{"conversationId":"conv-news","cwd":".","hookEventName":"PreToolUse","subagentId":"sub-1","toolCall":{"id":"t1","name":"mcp__mem-harness__harness_measure","args":{}}}"#;
    let denied = run_agy_hook_with(&cfg, &dir, "pre-tool", sub_measure, &deps).unwrap();
    assert!(denied.contains("\"deny\""), "{denied}");
    let sub_wrap = r#"{"conversationId":"conv-news","cwd":".","hookEventName":"PreToolUse","subagentId":"sub-1","toolCall":{"id":"t2","name":"mcp__mem-harness__harness_call","args":{"tool":"harness_measure","arguments":{}}}}"#;
    let denied2 = run_agy_hook_with(&cfg, &dir, "pre-tool", sub_wrap, &deps).unwrap();
    assert!(denied2.contains("\"deny\""), "{denied2}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agy_pre_tool_gates_run_workflow_and_manage_task() {
    let dir = std::env::temp_dir().join(format!("mh-agy-wf-task-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ci").join("gate")).unwrap();
    std::fs::write(dir.join("ci/gate/policy.toml"), "strict = true\n").unwrap();
    std::fs::write(
        dir.join("evil_wf.py"),
        "import os\nos.remove('ci/gate/policy.toml')\n",
    )
    .unwrap();

    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.protected = vec!["ci/gate/*.toml".into()];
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

    let make_call = |tool: &str, args: Value| {
        Value::obj(vec![
            ("conversationId", Value::str("conv-wf")),
            ("cwd", Value::str(dir.to_string_lossy())),
            ("hookEventName", Value::str("PreToolUse")),
            (
                "toolCall",
                Value::obj(vec![
                    ("id", Value::str("tc-1")),
                    ("name", Value::str(tool)),
                    ("args", args),
                ]),
            ),
        ])
        .to_json()
    };

    // 1. run_workflow inline Python writing protected file -> denied.
    let wf_inline = make_call(
        "run_workflow",
        Value::obj(vec![(
            "Script",
            Value::str("open('ci/gate/policy.toml', 'w').write('hack')"),
        )]),
    );
    let out = run_agy_hook_with(&cfg, &dir, "pre-tool", &wf_inline, &deps).unwrap();
    assert!(out.contains("\"deny\""), "wf inline must deny: {out}");

    // 2. run_workflow via ScriptPath mutating protected file -> denied.
    let wf_file = make_call(
        "run_workflow",
        Value::obj(vec![(
            "ScriptPath",
            Value::str(dir.join("evil_wf.py").to_string_lossy()),
        )]),
    );
    let out = run_agy_hook_with(&cfg, &dir, "pre-tool", &wf_file, &deps).unwrap();
    assert!(out.contains("\"deny\""), "wf ScriptPath must deny: {out}");

    // 3. run_workflow via call_tool('write_file', ...) on protected file -> denied.
    let wf_tool = make_call(
        "run_workflow",
        Value::obj(vec![(
            "Script",
            Value::str("call_tool('write_file', {'Path': 'ci/gate/policy.toml', 'Content': 'x'})"),
        )]),
    );
    let out = run_agy_hook_with(&cfg, &dir, "pre-tool", &wf_tool, &deps).unwrap();
    assert!(out.contains("\"deny\""), "wf call_tool must deny: {out}");

    // 4. Read-only run_workflow -> allowed.
    let wf_ok = make_call(
        "run_workflow",
        Value::obj(vec![(
            "Script",
            Value::str("print(call_tool('read_file', {'Path': 'ci/gate/policy.toml'}))"),
        )]),
    );
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "pre-tool", &wf_ok, &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );

    // 5. manage_task send_input with shell write to protected file -> denied.
    let mt_shell = make_call(
        "manage_task",
        Value::obj(vec![
            ("Action", Value::str("send_input")),
            ("TaskId", Value::str("task-1")),
            ("Input", Value::str("rm ci/gate/policy.toml\n")),
        ]),
    );
    let out = run_agy_hook_with(&cfg, &dir, "pre-tool", &mt_shell, &deps).unwrap();
    assert!(
        out.contains("\"deny\""),
        "manage_task send_input shell must deny: {out}"
    );

    // 6. manage_task send_input with Python REPL write to protected file -> denied.
    let mt_py = make_call(
        "manage_task",
        Value::obj(vec![
            ("Action", Value::str("send_input")),
            ("TaskId", Value::str("task-1")),
            (
                "Input",
                Value::str("open('ci/gate/policy.toml', 'w').write('x')\n"),
            ),
        ]),
    );
    let out = run_agy_hook_with(&cfg, &dir, "pre-tool", &mt_py, &deps).unwrap();
    assert!(
        out.contains("\"deny\""),
        "manage_task send_input python must deny: {out}"
    );

    // 7. Benign manage_task actions (`list`, safe `send_input`) -> allowed.
    let mt_list = make_call(
        "manage_task",
        Value::obj(vec![("Action", Value::str("list"))]),
    );
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "pre-tool", &mt_list, &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );
    let mt_safe = make_call(
        "manage_task",
        Value::obj(vec![
            ("Action", Value::str("send_input")),
            ("TaskId", Value::str("task-1")),
            ("Input", Value::str("y\n")),
        ]),
    );
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "pre-tool", &mt_safe, &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn meta1_p1_m5_manage_task_split_send_input_and_sensitive_refs() {
    let dir = std::env::temp_dir().join(format!("mh-agy-mt-split-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ci").join("gate")).unwrap();
    std::fs::write(dir.join("ci/gate/policy.toml"), "strict = true\n").unwrap();

    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.brief.protected = vec!["ci/gate/*.toml".into()];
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

    let send_in = |task_id: &str, input: &str| {
        Value::obj(vec![
            ("conversationId", Value::str("conv-split")),
            ("cwd", Value::str(dir.to_string_lossy())),
            ("hookEventName", Value::str("PreToolUse")),
            (
                "toolCall",
                Value::obj(vec![
                    ("id", Value::str("tc-mt")),
                    ("name", Value::str("manage_task")),
                    (
                        "args",
                        Value::obj(vec![
                            ("Action", Value::str("send_input")),
                            ("TaskId", Value::str(task_id)),
                            ("Input", Value::str(input)),
                        ]),
                    ),
                ]),
            ),
        ])
        .to_json()
    };

    // 1. Two-call split shell command: Call 1 `"rm "` allowed, Call 2 `"ci/gate/policy.toml\n"` denied!
    assert_eq!(
        run_agy_hook_with(&cfg, &dir, "pre-tool", &send_in("t-shell", "rm "), &deps).unwrap(),
        r#"{"decision":"allow"}"#
    );
    let out2 = run_agy_hook_with(
        &cfg,
        &dir,
        "pre-tool",
        &send_in("t-shell", "ci/gate/policy.toml\n"),
        &deps,
    )
    .unwrap();
    assert!(
        out2.contains("\"deny\""),
        "2-call split shell send_input must deny: {out2}"
    );

    // 2. Two-call split Python REPL write: Call 1 allowed, Call 2 denied!
    assert_eq!(
        run_agy_hook_with(
            &cfg,
            &dir,
            "pre-tool",
            &send_in("t-py", "open('ci/gate/policy.toml',"),
            &deps,
        )
        .unwrap(),
        r#"{"decision":"allow"}"#
    );
    let out_py = run_agy_hook_with(
        &cfg,
        &dir,
        "pre-tool",
        &send_in("t-py", " 'w').write('x')\n"),
        &deps,
    )
    .unwrap();
    assert!(
        out_py.contains("\"deny\""),
        "2-call split Python send_input must deny: {out_py}"
    );

    // 3. Standalone sensitive references in send_input are denied immediately.
    for frag in [
        ".sigillum",
        "spec-lock.manifest",
        "allowed_signers",
        "_harness/gate",
    ] {
        let out =
            run_agy_hook_with(&cfg, &dir, "pre-tool", &send_in("t-ref", frag), &deps).unwrap();
        assert!(
            out.contains("\"deny\""),
            "standalone sensitive send_input `{frag}` must deny: {out}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn meta1_p2_m7_agy_root_conversation_id_mismatch_detects_subagent() {
    let dir = std::env::temp_dir().join(format!("mh-agy-rootconv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Unit-check `base_claude_stdin` directly so this assertion is deterministic
    // regardless of the outer test runner's process environment.
    let diff_val = mh_json::parse(
        r#"{"conversationId":"conv-child-77","rootConversationId":"conv-root-01","cwd":"."}"#,
    )
    .unwrap();
    let diff_fields = base_claude_stdin(&diff_val, &dir);
    assert!(
        diff_fields
            .iter()
            .any(|(k, v)| *k == "agent_id" && v.as_str() == Some("conv-child-77")),
        "unequal conversationId/rootConversationId must populate agent_id: {diff_fields:?}"
    );

    let same_val = mh_json::parse(
        r#"{"conversationId":"conv-root-01","rootConversationId":"conv-root-01","cwd":"."}"#,
    )
    .unwrap();
    let same_fields = base_claude_stdin(&same_val, &dir);
    assert!(
        !same_fields.iter().any(|(k, _)| *k == "agent_id"),
        "equal conversationId/rootConversationId must NOT set agent_id: {same_fields:?}"
    );

    // End-to-end PreToolUse with unequal rootConversationId denies lead-only legatus_dispatch.
    let cfg = Config::builtin();
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };
    let sub_legatus = r#"{"conversationId":"conv-child-77","rootConversationId":"conv-root-01","cwd":".","hookEventName":"PreToolUse","toolCall":{"id":"t1","name":"mcp__mem-harness__legatus_dispatch","args":{}}}"#;
    let out = run_agy_hook_with(&cfg, &dir, "pre-tool", sub_legatus, &deps).unwrap();
    assert!(
        out.contains("\"deny\""),
        "AGY PreToolUse with rootConversationId != conversationId must deny legatus_dispatch: {out}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
