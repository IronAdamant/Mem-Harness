use super::*;
use std::time::Duration;

pub(super) fn cfg_project() -> (Config, std::path::PathBuf) {
    let mut cfg = Config::builtin();
    cfg.brief.command_timeout_s = 1;
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-hook", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    (cfg, dir)
}

pub(super) fn parse(s: &str) -> Value {
    assert!(!s.contains('\n'));
    mh_json::parse(s).unwrap()
}

pub(super) fn no_cmd(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
    Err(format!("{p} not found on PATH"))
}

pub(super) fn no_feed(_: &str, _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
    Err("libellus not found".into())
}

/// The hook with nothing real reached: no commands, no readiness, the
/// harness folder inside `dir`.
pub(super) fn run_hook(
    cfg: &Config,
    dir: &Path,
    event: &str,
    stdin: &str,
) -> Result<String, String> {
    let ready = |_: &Config, _: &Path| Vec::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };
    run_hook_with(cfg, dir, event, stdin, &deps)
}

pub(super) fn rd(name: &str, ready: Option<bool>, state: &str, summary: &str) -> Readiness {
    Readiness {
        backend: name.into(),
        cli: name.into(),
        ready,
        state: state.into(),
        summary: summary.into(),
        fix: (ready == Some(false)).then(|| "stele_index paths=[\"src\"]".to_string()),
        version: None,
        behind_commits: None,
        analysed_at: None,
        reviewer_tools: Vec::new(),
        groups_off: Vec::new(),
        health: None,
    }
}

/// Session start says which backends can answer, drops "call
/// harness_init" for stores the first write makes, prints a finished
/// job once and names last session's unused backends.
#[test]
fn session_start_tells_readiness_jobs_and_last_use() {
    let mut cfg = Config::builtin();
    cfg.brief.command_timeout_s = 1;
    cfg.brief_sections.clear();
    for s in &mut cfg.stores {
        s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
    }
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-start", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let harness = dir.join("_harness");
    let rec = mh_core::inbox::Record {
        backend: "probatio".into(),
        job_id: "j-7".into(),
        tool: "probatio_mutate_diff".into(),
        status: "failed".into(),
        summary: "baseline tests fail".into(),
        failed: true,
        status_tool: "probatio_job_status".into(),
        started_at: String::new(),
        ended_at: String::new(),
    };
    mh_core::inbox::write(&mh_core::inbox::dir(&harness), &rec).unwrap();
    let mut s = mh_core::usage::Session {
        id: "1-1".into(),
        ended: true,
        ..Default::default()
    };
    for (n, c) in [("stele", 4), ("probatio", 0)] {
        s.backends.push(mh_core::usage::BackendUse {
            name: n.into(),
            calls: c,
            ..Default::default()
        });
    }
    mh_core::usage::save(&mh_core::usage::dir(&harness), &s).unwrap();
    // A linked worktree's first write of the shared exclude file.
    let shared = "- Added tool-store ignores to /r/.git/info/exclude, shared by every worktree of this repo.";
    mh_core::inbox::add_setup_note(&harness, shared).unwrap();
    let ready = |_: &Config, _: &Path| {
        vec![
            rd("stele", Some(false), "empty", "0 documents indexed"),
            rd("hub", Some(true), "ready", "1 agent"),
            Readiness {
                fix: None,
                ..rd(
                    "chisel",
                    Some(true),
                    "ready",
                    "3 commits; analysed at 25311c8a66, HEAD a38708367b, 2 commits behind, the next read call brings it up to date",
                )
            },
            rd(
                "libellus",
                Some(true),
                "missing",
                "no store; the first write creates it",
            ),
            rd(
                "adsertio",
                None,
                "unknown",
                "unknown: upgrade adsertio to 1.6.0 or later",
            ),
        ]
    };
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(harness.clone()),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };
    let text = |out: String| {
        parse(&out)
            .get("hookSpecificOutput")
            .and_then(|h| h.get("additionalContext"))
            .and_then(Value::as_str)
            .unwrap()
            .to_string()
    };
    let t = text(run_hook_with(&cfg, &dir, "session-start", "{}", &deps).unwrap());
    assert!(
        t.contains("- ready: hub; ready, store made by the first write: libellus"),
        "{t}"
    );
    assert!(
        t.contains(
            "- stele: not ready (empty): 0 documents indexed; fix: stele_index paths=[\"src\"]"
        ),
        "{t}"
    );
    assert!(t.contains("(upgrade to): adsertio 1.6.0"), "{t}");
    // libellus makes its store itself; relatum and adsertio do not say so.
    assert!(
        t.contains("- Not created yet here: relatum, adsertio. Call harness_init"),
        "{t}"
    );
    assert!(t.contains("`.swarmwork/`"), "{t}");
    assert!(
        t.contains("## Since last session\n- probatio job j-7 FAILED"),
        "{t}"
    );
    assert!(t.contains("0 calls: probatio; stele 4"), "{t}");
    let setup = t.split("\n\n").find(|p| p.starts_with("## Setup")).unwrap();
    assert!(setup.contains(shared), "{t}");
    // Delivered once; readiness saved for the sub-agents' briefs.
    let again = text(run_hook_with(&cfg, &dir, "session-start", "{}", &deps).unwrap());
    assert!(!again.contains("j-7"), "{again}");
    assert!(!again.contains("tool-store ignores"), "{again}");
    let sub = text(
        run_hook_with(
            &cfg,
            &dir,
            "subagent-start",
            r#"{"agent_type":"Explore","agent_id":"a1"}"#,
            &Deps {
                ready: &|_: &Config, _: &Path| panic!("a sub-agent's brief runs no check"),
                ..deps
            },
        )
        .unwrap(),
    );
    assert!(
        sub.contains("- stele: not ready (empty): 0 documents indexed"),
        "{sub}"
    );
    assert!(!sub.contains("Since last session"), "{sub}");
    // F3 (2026-12-11): the session start, which has just asked, gives
    // the distance; the saved check behind a sub-agent's brief does not,
    // and says how old it is.
    assert!(
        t.contains("- chisel: ready, 2 commits behind, the next read call"),
        "{t}"
    );
    assert!(!sub.contains("commits behind"), "{sub}");
    assert!(sub.contains("- ready: hub, chisel;"), "{sub}");
    assert!(
        sub.contains("- Readiness as of the session start under a minute ago: a map behind HEAD is brought up to date by the next read call; harness_status asks now."),
        "{sub}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

pub(super) fn reply(req: &str, read: u64) -> String {
    format!(
        r#"{{"type":"assistant","requestId":"{req}","timestamp":"2026-11-29T06:28:00Z","message":{{"model":"claude-opus-5-5","id":"m","content":[],"usage":{{"input_tokens":2,"cache_creation_input_tokens":8,"cache_read_input_tokens":{read},"output_tokens":5}}}}}}"#
    )
}

pub(super) fn context_of(out: &str) -> String {
    parse(out)
        .get("hookSpecificOutput")
        .and_then(|h| h.get("additionalContext"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// PostToolUse tells each agent once per figure from its own record,
/// and gives ended jobs to the main agent only (and its Stop).
#[test]
fn post_tool_tells_context_figures_once_and_jobs_to_the_main_agent() {
    let (cfg, _) = cfg_project();
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-post", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("s1").join("subagents")).unwrap();
    let main = dir.join("s1.jsonl");
    let sub = dir.join("s1").join("subagents").join("agent-a9.jsonl");
    std::fs::write(&main, reply("r1", 100_000) + "\n").unwrap();
    std::fs::write(&sub, reply("r2", 310_000) + "\n").unwrap();
    let input = |agent: &str| {
        let mut v = Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("transcript_path", Value::str(main.display().to_string())),
            ("hook_event_name", Value::str("PostToolUse")),
        ]);
        if !agent.is_empty() {
            v.set("agent_id", Value::str(agent));
            v.set("agent_type", Value::str("general-purpose"));
        }
        v.to_json()
    };
    assert_eq!(run_hook(&cfg, &dir, "post-tool", &input("")).unwrap(), "{}");
    // Past four fifths of the hand-back line and the plan line: the
    // sub-agent is told once to start nothing new (no figure); its
    // lead hears of the plan line.
    let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap());
    assert_eq!(t, crate::context::NEAR_TEXT);
    assert_eq!(
        run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap(),
        "{}"
    );
    let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("")).unwrap());
    assert!(
        t.contains("`general-purpose-a9` (general-purpose, agent id a9) passed its plan line"),
        "{t}"
    );
    std::fs::write(&sub, reply("r3", 360_000) + "\n").unwrap();
    let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap());
    assert!(t.contains("hand back now"), "{t}");
    assert!(!t.chars().any(|c| c.is_ascii_digit()), "{t}");
    assert_eq!(
        run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap(),
        "{}"
    );
    let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("")).unwrap());
    assert!(t.contains("reached its hand-back line"), "{t}");
    assert_eq!(run_hook(&cfg, &dir, "post-tool", &input("")).unwrap(), "{}");

    let rec = mh_core::inbox::Record {
        backend: "stele".into(),
        job_id: "j1".into(),
        tool: "stele_index".into(),
        status: "completed".into(),
        summary: "412 documents".into(),
        failed: false,
        status_tool: String::new(),
        started_at: String::new(),
        ended_at: String::new(),
    };
    let inbox = mh_core::inbox::dir(&dir.join("_harness"));
    mh_core::inbox::write(&inbox, &rec).unwrap();
    // A sub-agent's call does not take the main agent's news.
    assert_eq!(
        run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap(),
        "{}"
    );
    let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("")).unwrap());
    assert!(
        t.contains("- stele job j1 completed (from stele_index): 412 documents"),
        "{t}"
    );
    assert_eq!(run_hook(&cfg, &dir, "post-tool", &input("")).unwrap(), "{}");
    // At Stop, an ended job keeps the main agent going once.
    mh_core::inbox::write(&inbox, &rec).unwrap();
    let out = parse(&run_hook(&cfg, &dir, "stop", r#"{"session_id":"s1"}"#).unwrap());
    assert_eq!(out.get("decision").and_then(Value::as_str), Some("block"));
    assert!(out
        .get("reason")
        .and_then(Value::as_str)
        .unwrap()
        .contains("stele job j1"));
    mh_core::inbox::write(&inbox, &rec).unwrap();
    let active = r#"{"session_id":"s1","stop_hook_active":true}"#;
    assert_eq!(run_hook(&cfg, &dir, "stop", active).unwrap(), "{}");
    // And the next prompt carries it.
    let t = context_of(&run_hook(&cfg, &dir, "prompt-submit", "{}").unwrap());
    assert!(t.contains("stele job j1"), "{t}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Spend goes to Libellus only where its store exists, under the
/// sub-agent's own name, from the sub-agent's own record.
#[test]
fn spend_is_fed_only_into_an_existing_libellus_store() {
    let (mut cfg, _) = cfg_project();
    for s in &mut cfg.stores {
        s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
    }
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-spend", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("s1").join("subagents")).unwrap();
    let main = dir.join("s1.jsonl");
    std::fs::write(&main, reply("main-1", 5) + "\n").unwrap();
    std::fs::write(
        dir.join("s1")
            .join("subagents")
            .join("agent-a9b8c7d6e5.jsonl"),
        reply("sub-1", 7) + "\n",
    )
    .unwrap();
    let sent = std::sync::Mutex::new(Vec::<String>::new());
    let feed = |input: &str, _: &Path, _: Duration| -> Result<crate::CmdOut, String> {
        sent.lock().unwrap().push(input.to_string());
        Ok(crate::CmdOut {
            code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    };
    let ready = |_: &Config, _: &Path| Vec::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &feed,
        now: 1_000_000,
    };
    let input = format!(
        r#"{{"session_id":"s1","transcript_path":{:?},"agent_id":"a9b8c7d6e5","agent_type":"Explore"}}"#,
        main.display().to_string()
    );
    run_hook_with(&cfg, &dir, "subagent-stop", &input, &deps).unwrap();
    assert!(sent.lock().unwrap().is_empty(), "no .libellus, nothing fed");
    assert!(!dir.join(".libellus").exists());
    std::fs::create_dir_all(dir.join(".libellus")).unwrap();
    run_hook_with(&cfg, &dir, "subagent-stop", &input, &deps).unwrap();
    let main_in = format!(
        r#"{{"session_id":"s1","transcript_path":{:?}}}"#,
        main.display().to_string()
    );
    run_hook_with(&cfg, &dir, "stop", &main_in, &deps).unwrap();
    let got = sent.lock().unwrap().clone();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(
        got[0].contains(r#""agent":"explore-b8c7d6e5""#) && got[0].contains(r#""key":"sub-1""#),
        "{}",
        got[0]
    );
    assert!(
        got[1].contains(r#""agent":"main""#) && got[1].contains(r#""key":"main-1""#),
        "{}",
        got[1]
    );
    let _ = std::fs::remove_dir_all(&dir);
}
