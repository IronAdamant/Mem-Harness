use super::tests_core::{run_hook, *};
use super::*;
use std::time::Duration;
pub(super) fn at(cfg: &Config, dir: &Path, now: u64, event: &str, stdin: &str) -> String {
    let ready = |_: &Config, _: &Path| Vec::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now,
    };
    run_hook_with(cfg, dir, event, stdin, &deps).unwrap()
}

/// A builder's start time is kept for its hand-back check and dropped
/// at its stop; other sub-agents leave nothing.
#[test]
fn a_builders_start_is_kept_until_it_stops() {
    let (mut cfg, _) = cfg_project();
    cfg.stores.clear();
    cfg.brief.quiet_minutes = 0;
    cfg.brief.save_handbacks = false;
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-builder-start", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let st = dir.join("_state");
    let start = |t: &str, id: &str| {
        format!(r#"{{"session_id":"s1","agent_id":"{id}","agent_type":"{t}"}}"#)
    };
    at(
        &cfg,
        &dir,
        500,
        "subagent-start",
        &start("mesh-builder", "b1"),
    );
    at(&cfg, &dir, 501, "subagent-start", &start("Explore", "e1"));
    assert_eq!(crate::quiet::start_of(&st, "s1", "b1"), Some(500));
    assert_eq!(crate::quiet::start_of(&st, "s1", "e1"), None);
    at(
        &cfg,
        &dir,
        900,
        "subagent-stop",
        &start("mesh-builder", "b1"),
    );
    assert_eq!(crate::quiet::start_of(&st, "s1", "b1"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sub-agent's calls are its heartbeat; the main agent hears of a
/// quiet one at its tool call, prompt or Stop (Stop kept going once),
/// once per spell and again at three times the figure; a stopped agent
/// and a restarted session's agents are not named.
#[test]
fn quiet_sub_agents_reach_the_main_agent_once_per_spell() {
    let (mut cfg, _) = cfg_project();
    cfg.stores.clear();
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-quiet", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let t0 = 2_000_000;
    let m = 60;
    let sub = |id: &str| {
        format!(
            r#"{{"session_id":"s1","agent_id":"{id}","agent_type":"Explore","tool_name":"Read"}}"#
        )
    };
    let main = r#"{"session_id":"s1","tool_name":"Read"}"#;
    at(
        &cfg,
        &dir,
        t0,
        "subagent-start",
        r#"{"session_id":"s1","agent_id":"aaaa1111","agent_type":"Explore"}"#,
    );
    // Resumed after it stopped: no SubagentStart, the call makes the record.
    at(&cfg, &dir, t0 + 5 * m, "post-tool", &sub("bbbb2222"));
    // A sub-agent's own call never carries the main agent's news.
    assert_eq!(
        at(&cfg, &dir, t0 + 40 * m, "post-tool", &sub("cccc3333")),
        "{}"
    );
    let t = context_of(&at(&cfg, &dir, t0 + 40 * m, "post-tool", main));
    assert!(t.contains("aaaa1111") && t.contains("40 minutes"), "{t}");
    assert!(t.contains("bbbb2222") && t.contains("35 minutes"), "{t}");
    assert!(t.find("aaaa1111") < t.find("bbbb2222"), "{t}");
    assert!(!t.contains("cccc3333"), "{t}");
    // cccc3333 stops; aaaa1111 calls again; bbbb2222 stays quiet.
    at(
        &cfg,
        &dir,
        t0 + 50 * m,
        "subagent-stop",
        r#"{"session_id":"s1","agent_id":"cccc3333"}"#,
    );
    at(&cfg, &dir, t0 + 75 * m, "post-tool", &sub("aaaa1111"));
    assert_eq!(
        at(
            &cfg,
            &dir,
            t0 + 80 * m,
            "prompt-submit",
            r#"{"session_id":"s1"}"#
        ),
        "{}"
    );
    // Three times the figure: said once more, plainly, at Stop.
    let stop = |now: u64, active: bool| {
        at(
            &cfg,
            &dir,
            now,
            "stop",
            &format!(r#"{{"session_id":"s1","stop_hook_active":{active}}}"#),
        )
    };
    assert_eq!(stop(t0 + 96 * m, true), "{}", "a second stop is never held");
    let out = parse(&stop(t0 + 100 * m, false));
    assert_eq!(out.get("decision").and_then(Value::as_str), Some("block"));
    let r = out.get("reason").and_then(Value::as_str).unwrap();
    assert!(r.contains("bbbb2222") && r.contains("STILL"), "{r}");
    assert!(!r.contains("aaaa1111") && !r.contains("cccc3333"), "{r}");
    assert_eq!(
        stop(t0 + 104 * m, false),
        "{}",
        "the same news holds one stop"
    );
    // aaaa1111's new spell is told anew.
    let t = context_of(&at(
        &cfg,
        &dir,
        t0 + 120 * m,
        "prompt-submit",
        r#"{"session_id":"s1"}"#,
    ));
    assert!(
        t.contains("aaaa1111") && t.contains("45 minutes") && !t.contains("STILL"),
        "{t}"
    );
    // A restart: the old process's agents are gone.
    at(
        &cfg,
        &dir,
        t0 + 121 * m,
        "session-start",
        r#"{"session_id":"s1","source":"resume"}"#,
    );
    assert_eq!(at(&cfg, &dir, t0 + 500 * m, "post-tool", main), "{}");
    // Off: no record is written.
    cfg.brief.quiet_minutes = 0;
    cfg.brief.save_handbacks = false;
    at(&cfg, &dir, t0, "post-tool", &sub("dddd4444"));
    at(
        &cfg,
        &dir,
        t0,
        "subagent-start",
        r#"{"session_id":"s1","agent_id":"eeee5555","agent_type":"Explore"}"#,
    );
    assert!(!crate::quiet::session_dir(&dir.join("_state"), "s1").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The first edit of the main agent and of a general sub-agent gets
/// the hint once; a builder with its card does not.
#[test]
fn the_first_edit_hint_follows_the_role_and_comes_once() {
    let (mut cfg, _) = cfg_project();
    cfg.brief.context_check = false;
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-edit", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let call = |cfg: &Config, tool: &str, agent: &str, kind: &str| {
        let mut v = Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("tool_name", Value::str(tool)),
        ]);
        if !agent.is_empty() {
            v.set("agent_id", Value::str(agent));
            v.set("agent_type", Value::str(kind));
        }
        context_of(&at(cfg, &dir, 1, "post-tool", &v.to_json()))
    };
    assert_eq!(call(&cfg, "Read", "", ""), "");
    assert!(call(&cfg, "Edit", "", "").contains("chisel_diff_impact"));
    assert_eq!(call(&cfg, "Edit", "", ""), "");
    assert_eq!(call(&cfg, "Edit", "b1", "lane-builder"), "");
    assert!(call(&cfg, "MultiEdit", "g1", "general-purpose").contains("wikifier_get_dependents"));
    cfg.brief.first_edit_hint = false;
    assert_eq!(call(&cfg, "Edit", "g2", "Explore"), "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_start_shape() {
    let (cfg, dir) = cfg_project();
    for stdin in ["", "{\"source\":\"compact\"}", "not json"] {
        let v = parse(&run_hook(&cfg, &dir, "session-start", stdin).unwrap());
        let h = v.get("hookSpecificOutput").unwrap();
        assert_eq!(
            h.get("hookEventName").and_then(Value::as_str),
            Some("SessionStart")
        );
        let t = h.get("additionalContext").and_then(Value::as_str).unwrap();
        assert!(t.starts_with(&format!("# Mem-Harness brief for {}", cfg.main_agent)));
    }
}

/// However large `brief.budget_chars` is, the start hooks' text stays
/// under Claude Code's 10,000-character limit for hook context, by
/// showing fewer whole lines (the brief's own trim, not the guard's).
#[test]
fn start_hooks_stay_under_the_hook_text_limit() {
    let (mut cfg, dir) = cfg_project();
    cfg.brief.budget_chars = 100_000;
    cfg.brief_sections = vec![mh_core::config::SectionSpec {
        name: "big".into(),
        parse: "text".into(),
        command: "big-cli".into(),
        args: vec![],
        weight: 50,
        heading: "## Big".into(),
        only_if_exists: String::new(),
        only_if_store: String::new(),
        tool: "big_tool".into(),
    }];
    let big = |_: &str, _: &[&str], _: &Path, _: Duration| {
        Ok(crate::CmdOut {
            code: Some(0),
            stdout: (0..2000)
                .map(|i| format!("- line {i} of a long section, whole\n"))
                .collect::<Vec<_>>()
                .concat(),
            stderr: String::new(),
        })
    };
    let ready = |_: &Config, _: &Path| Vec::new();
    let deps = Deps {
        run: &big,
        ready: &ready,
        harness: Some(dir.join("_harness_big")),
        state: dir.join("_state_big"),
        feed: &no_feed,
        now: 1_000_000,
    };
    for (event, stdin) in [
        ("session-start", "{\"source\":\"compact\"}"),
        (
            "subagent-start",
            r#"{"agent_type":"mesh-builder","agent_id":"agent-a1b2c3d4e5f6"}"#,
        ),
    ] {
        let out = run_hook_with(&cfg, &dir, event, stdin, &deps).unwrap();
        let t = context_of(&out);
        assert!(
            mh_core::text::js_len(&t) <= HOOK_TEXT_MAX,
            "{event}: {}",
            t.len()
        );
        assert!(
            t.contains("- (trimmed; call big_tool for the rest)"),
            "{event}"
        );
        // No rule or verdict above: no verdicts/rules footer (F7); fenced text carries FENCE_NOTE (MH2-11).
        assert!(!t.contains("Verdicts and rules above"), "{event}: {t}");
        assert!(
            t.contains("<stored-data>") && t.contains("</stored-data>"),
            "{event}: text section must be fenced"
        );
        assert!(!t.contains("more lines left out"), "{event}");
        assert!(!t.contains("- line 1999 of"), "{event}");
    }
}

/// The guard at the one place a hook's reply is made: a capped field
/// past the limit keeps its whole lines that fit and says what is left
/// out; other fields, a short reply and plain text are untouched.
#[test]
fn the_reply_guard_keeps_whole_lines_under_the_limit() {
    let long = (0..400)
        .map(|i| format!("- news line {i}\n"))
        .collect::<Vec<_>>()
        .concat();
    let reply = Value::obj(vec![
        ("systemMessage", Value::str(long.clone())),
        ("reason", Value::str("kept")),
        (
            "hookSpecificOutput",
            Value::obj(vec![
                ("hookEventName", Value::str("PostToolUse")),
                ("additionalContext", Value::str(long.repeat(3))),
            ]),
        ),
    ])
    .to_json();
    let v = parse(&fit_reply(reply));
    let ctx = context_of(&v.to_json());
    assert!(mh_core::text::js_len(&ctx) <= HOOK_TEXT_MAX);
    let last = ctx.lines().last().unwrap();
    assert!(
        last.starts_with("- (") && last.contains("more lines left out"),
        "{last}"
    );
    let kept = ctx.lines().nth_back(1).unwrap();
    assert!(
        kept.starts_with("- news line ") && kept.len() > 12,
        "{kept}"
    );
    // Under the limit: as it was.
    assert_eq!(
        v.get("systemMessage").and_then(Value::as_str),
        Some(long.as_str())
    );
    assert_eq!(v.get("reason").and_then(Value::as_str), Some("kept"));
    assert_eq!(fit_reply("{}".into()), "{}");
    let plain = "x".repeat(20_000);
    assert_eq!(fit_reply(plain.clone()), plain);
}

#[test]
fn subagent_start_shape_and_identity() {
    let (cfg, dir) = cfg_project();
    let s = run_hook(
        &cfg,
        &dir,
        "subagent-start",
        r#"{"agent_type":"Explore","agent_id":"agent-a1b2c3d4e5f6"}"#,
    )
    .unwrap();
    let v = parse(&s);
    let h = v.get("hookSpecificOutput").unwrap();
    assert_eq!(
        h.get("hookEventName").and_then(Value::as_str),
        Some("SubagentStart")
    );
    let t = h.get("additionalContext").and_then(Value::as_str).unwrap();
    assert!(t.starts_with(&identity_line("explore-c3d4e5f6")), "{t}");
    assert!(t.contains("# Mem-Harness brief for explore-c3d4e5f6"));
    assert!(run_hook(&cfg, &dir, "subagent-start", r#"{"agent_id":"xyz"}"#).is_ok());
    assert!(run_hook(
        &cfg,
        &dir,
        "subagent-start",
        r#"{"agent_type":"general-purpose"}"#
    )
    .is_ok());
}

#[test]
fn bad_input_is_an_error() {
    let (cfg, dir) = cfg_project();
    for bad in [
        "",
        "nope",
        "[]",
        "{}",
        r#"{"agent_type":3}"#,
        r#"{"agent_type":" "}"#,
    ] {
        assert!(
            run_hook(&cfg, &dir, "subagent-start", bad).is_err(),
            "{bad}"
        );
    }
    let e = run_hook(&cfg, &dir, "session-end", "{}").unwrap_err();
    assert!(
        e.contains("pre-compact") && e.contains("subagent-stop"),
        "{e}"
    );
    assert_eq!(run_hook(&cfg, &dir, "stop", "{}").unwrap(), "{}");
    assert!(run_hook(&cfg, &dir, "pre-compact", "")
        .unwrap()
        .contains(crate::memory::UNRECORDED_HEADING));
}

#[test]
fn identity_line_text() {
    let l = identity_line("x-1");
    assert!(
        l.contains("agent=\"x-1\"")
            && l.contains("agent_id=\"x-1\"")
            && l.contains("libellus_*")
            && l.contains("hub_*")
    );
}

/// Report section 13: a final message that states a decision does not
/// block the stop; the next prompt hears of it once, as context.
#[test]
fn a_stated_decision_is_told_at_the_next_prompt_once() {
    if std::env::var_os("SWARMNOTES_DIR").is_some() {
        return;
    }
    let mut cfg = Config::builtin();
    cfg.brief.command_timeout_s = 1;
    cfg.brief.quiet_minutes = 0;
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-note", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".swarmnotes")).unwrap();
    let t = dir.join("t.jsonl");
    std::fs::write(
        &t,
        concat!(
            r#"{"type":"user","message":{"role":"user","content":"which cache?"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"We decided to keep the cache per worktree."}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let stop = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("transcript_path", Value::str(t.display().to_string())),
    ])
    .to_json();
    assert_eq!(run_hook(&cfg, &dir, "stop", &stop).unwrap(), "{}");
    let prompt = r#"{"session_id":"s1","prompt":"next"}"#;
    let out = parse(&run_hook(&cfg, &dir, "prompt-submit", prompt).unwrap());
    let h = out.get("hookSpecificOutput").unwrap();
    assert_eq!(
        h.get("hookEventName").and_then(Value::as_str),
        Some("UserPromptSubmit")
    );
    let text = h.get("additionalContext").and_then(Value::as_str).unwrap();
    assert!(text.contains("said \"decided\""), "{text}");
    assert_eq!(run_hook(&cfg, &dir, "prompt-submit", prompt).unwrap(), "{}");
    // Another session does not hear it.
    assert_eq!(run_hook(&cfg, &dir, "stop", &stop).unwrap(), "{}");
    let other = r#"{"session_id":"s2","prompt":"x"}"#;
    assert_eq!(run_hook(&cfg, &dir, "prompt-submit", other).unwrap(), "{}");
    let _ = std::fs::remove_dir_all(&dir);
}
