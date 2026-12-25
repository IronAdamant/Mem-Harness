use super::tests_core::*;
use super::tests_hub::*;
use super::tests_quiet::*;
use super::*;
use std::time::Duration;
#[test]
fn praxis_start_and_subagent_stop_bind_episodes_and_handle_disposed() {
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.stores.clear();
    cfg.brief.save_handbacks = false;
    cfg.brief.quiet_minutes = 0;
    cfg.brief.praxis_mode = "autonomous".into();
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-praxis", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let calls = std::sync::Mutex::new(Vec::<Vec<String>>::new());
    let run = |p: &str, a: &[&str], _: &Path, _: Duration| {
        if p != "praxis" {
            return Err(format!("{p} not found on PATH"));
        }
        calls
            .lock()
            .unwrap()
            .push(a.iter().map(|s| s.to_string()).collect());
        if a.first() == Some(&"select") {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: r#"{"episode_token":"ep_sub1","lessons":[{"id":"les_7"}],"oracles":[],"brief_fenced":"<stored-data>\n- les_7: verify\n</stored-data>"}"#.into(),
                stderr: String::new(),
            })
        } else {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: r#"{"ok":true}"#.into(),
                stderr: String::new(),
            })
        }
    };
    let ready = |_: &Config, _: &Path| Vec::new();
    let deps = Deps {
        run: &run,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };

    let start = concat!(
        r#"{"session_id":"s-p","agent_id":"b7","#,
        r#""agent_type":"builder","model_id":"claude-opus"}"#
    );
    let out = run_hook_with(&cfg, &dir, "subagent-start", start, &deps).unwrap();
    let v = parse(&out);
    let ctx = v
        .get("hookSpecificOutput")
        .and_then(|h| h.get("additionalContext"))
        .and_then(Value::as_str)
        .unwrap();
    assert!(ctx.contains("## Praxis (episode: ep_sub1)"), "{ctx}");
    assert!(mh_core::text::js_len(ctx) <= BRIEF_ROOM);

    // Abnormal stop (DISPOSED) must pass --terminated-abnormally + saved episode_token.
    let stop = concat!(
        r#"{"session_id":"s-p","agent_id":"b7","#,
        r#""agent_type":"builder","timed_out":true}"#
    );
    assert_eq!(
        run_hook_with(&cfg, &dir, "subagent-stop", stop, &deps).unwrap(),
        "{}"
    );
    let log = calls.lock().unwrap();
    assert_eq!(log.len(), 4, "{log:?}");
    let has_pair = |k: &str, v: &str| log[1].windows(2).any(|w| w == [k, v]);
    assert!(log[1].iter().any(|a| a == "--terminated-abnormally"));
    assert!(has_pair("--episode-token", "ep_sub1"));
    assert!(has_pair("--injected-lessons", "les_7"));
    assert_eq!(log[2], ["distill", "--json"]);
    assert_eq!(log[3], ["evaluate", "--json"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The hook at a given time with a given command runner.
fn at_run(
    cfg: &Config,
    dir: &Path,
    now: u64,
    event: &str,
    stdin: &str,
    run: &crate::brief::Runner,
) -> String {
    let ready = |_: &Config, _: &Path| Vec::new();
    let deps = Deps {
        run,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now,
    };
    run_hook_with(cfg, dir, event, stdin, &deps).unwrap()
}

fn scratch(tag: &str) -> (Config, PathBuf) {
    let (mut cfg, _) = cfg_project();
    for s in &mut cfg.stores {
        s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
    }
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (cfg, dir)
}

/// The field's fault (2026-12-17): the host's summary agents (no type)
/// were announced as agents that handed back. A compaction summary is
/// saved and announced as one; a session recap is saved and not
/// announced; each file's name and header say which it is.
#[test]
fn a_compaction_summary_and_a_session_recap_are_not_hand_backs() {
    let (cfg, dir) = scratch("summaries");
    let stop = |id: &str, text: &str| {
        Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("agent_id", Value::str(id)),
            ("agent_type", Value::str("")),
            ("last_assistant_message", Value::str(text)),
        ])
        .to_json()
    };
    at(
        &cfg,
        &dir,
        1_796_896_800,
        "subagent-stop",
        &stop(
            "a74b283506ae6dfb9",
            "<summary>\n1. Primary Request and Intent:\n   build item 2\n</summary>",
        ),
    );
    at(
        &cfg,
        &dir,
        1_796_896_801,
        "subagent-stop",
        &stop(
            "a58cbb37a14550c7a",
            "Fixing the look of the models; seven builders are running. Next: read each hand-back.",
        ),
    );
    let folder = dir.join(crate::handback::DIR);
    let names = md_files(&folder);
    assert_eq!(
        names,
        [
            "20261210T100000Z-compaction-summary-sub-6ae6dfb9.md",
            "20261210T100001Z-session-recap-sub-14550c7a.md"
        ]
    );
    let first = std::fs::read_to_string(folder.join(&names[0])).unwrap();
    assert!(
        first.starts_with("Compaction summary (the host's summary of an agent's context"),
        "{first}"
    );
    assert_eq!(first.lines().nth(1), Some("<summary>"));
    let t = context_of(&at(
        &cfg,
        &dir,
        1_796_896_802,
        "post-tool",
        r#"{"session_id":"s1","tool_name":"Read"}"#,
    ));
    assert!(t.contains("- a compaction summary (the host's summary of an agent's context; not a report, and no agent handed back) is saved at `.swarmwork/handbacks/20261210T100000Z-compaction-summary-sub-6ae6dfb9.md`"), "{t}");
    assert!(
        !t.contains("handed back;") && !t.contains("session-recap"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The field's fault (2026-12-17, Q6): an agent whose result was
/// delivered by `SubagentHandback` (the host sends no SubagentStop
/// after it) stayed on the quiet list for hours; so did agents the
/// lead stopped with TaskStop. Both leave it, and the stopped one's
/// line shows what it left behind.
#[test]
fn the_quiet_list_drops_a_delivered_and_a_stopped_agent() {
    let (mut cfg, dir) = scratch("quiet-left");
    cfg.brief.quiet_minutes = 30;
    let t0 = 1_796_896_800;
    for (id, kind) in [
        ("w1", "web-fetch"),
        ("b1", "lane-builder"),
        ("b2", "lane-builder"),
        ("b3", "lane-builder"),
    ] {
        let start = format!(r#"{{"session_id":"s1","agent_id":"{id}","agent_type":"{kind}"}}"#);
        at(&cfg, &dir, t0, "subagent-start", &start);
    }
    // w1 delivers its result; no stop follows.
    let hb = r#"{"session_id":"s1","agent_id":"w1","agent_type":"web-fetch","tool_name":"SubagentHandback","tool_input":{"message":"The page says X."}}"#;
    at(&cfg, &dir, t0 + 60, "post-tool", hb);
    // The lead stops b1 (running) and b2 (already gone).
    let git_and_vigil = |p: &str,
                         a: &[&str],
                         _: &Path,
                         _: Duration|
     -> Result<crate::CmdOut, String> {
        let ok = |o: &str| {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: o.into(),
                stderr: String::new(),
            })
        };
        match (p, a.first().copied()) {
            (_, Some("list")) => ok(
                r#"{"groups":[{"id":"bseed1","class":"task","owner":"lane-builder b1","state":"idle","command":"bash seeds.sh","age_secs":600,"pgid":9001}]}"#,
            ),
            ("git", Some("rev-parse")) => ok("C:/wt/lane\n"),
            ("git", Some("status")) => ok(" M src/a.rs\n?? seeds.sh\n"),
            _ => Err("not here".into()),
        }
    };
    let stop_b = |id: &str, answer: &str| {
        format!(
            r#"{{"session_id":"s1","tool_name":"TaskStop","tool_input":{{"task_id":"{id}"}},"tool_response":{answer}}}"#
        )
    };
    let lead = at_run(
        &cfg,
        &dir,
        t0 + 120,
        "post-tool",
        &stop_b(
            "b1",
            r#"{"message":"Successfully stopped task: b1 (Lane)","task_id":"b1","task_type":"local_agent"}"#,
        ),
        &git_and_vigil,
    );
    let lead = context_of(&lead);
    assert!(
        !lead.contains("stopped by you"),
        "said at the next call: {lead}"
    );
    assert!(
        lead.contains("`web-fetch-w1` (web-fetch) handed back"),
        "{lead}"
    );
    let mut t = context_of(&at_run(
        &cfg,
        &dir,
        t0 + 121,
        "post-tool",
        &stop_b("b2", r#""Error: No task found with ID: b2.""#),
        &git_and_vigil,
    ));
    // A TaskStop of a shell (not an agent) changes nothing.
    t += &context_of(&at_run(
        &cfg,
        &dir,
        t0 + 122,
        "post-tool",
        &stop_b("bzzzz", r#""ok""#),
        &git_and_vigil,
    ));
    t += &context_of(&at(
        &cfg,
        &dir,
        t0 + 123,
        "post-tool",
        r#"{"session_id":"s1","tool_name":"Read"}"#,
    ));
    assert!(t.contains("- `lane-builder-b1` (lane-builder) stopped by you before it handed back; still running from it: pid 9001 `bash seeds.sh` (10 min)"), "{t}");
    assert!(
        !t.contains("lane-builder-b2") && !t.contains("bzzzz"),
        "{t}"
    );
    // Only b3, still at work, is quiet.
    let q = context_of(&at(
        &cfg,
        &dir,
        t0 + 45 * 60,
        "post-tool",
        r#"{"session_id":"s1","tool_name":"Read"}"#,
    ));
    assert!(q.contains("lane-builder-b3"), "{q}");
    assert!(
        !q.contains("web-fetch-w1")
            && !q.contains("lane-builder-b1")
            && !q.contains("lane-builder-b2"),
        "{q}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A final hand-back shows the lead what the agent left behind (its
/// live processes from Vigil, its worktree's uncommitted files) and the
/// claims Adsertio recorded from its `verified:` lines; an Adsertio
/// without `ingest-report` is skipped without a word.
#[test]
fn a_hand_back_shows_what_it_left_and_the_claims_from_its_report() {
    let (cfg, dir) = scratch("left");
    let wt = dir.join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    let subs = dir.join("s1").join("subagents");
    std::fs::create_dir_all(&subs).unwrap();
    let edit = format!(
        r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"e1","name":"Edit","input":{{"file_path":{:?}}}}}]}}}}"#,
        wt.join("a.rs").display().to_string()
    );
    std::fs::write(subs.join("agent-b1.jsonl"), format!("{edit}\n")).unwrap();
    let asked = std::sync::Mutex::new(Vec::<String>::new());
    let with_ingest = std::sync::atomic::AtomicBool::new(true);
    let run = |p: &str, a: &[&str], d: &Path, _: Duration| -> Result<crate::CmdOut, String> {
        asked.lock().unwrap().push(format!("{p} {}", a.join(" ")));
        let ok = |o: &str| {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: o.into(),
                stderr: String::new(),
            })
        };
        match (p, a.first().copied()) {
            (_, Some("list")) => ok(
                r#"{"groups":[{"id":"bt","class":"task","owner":"lane-builder b1","state":"gone (exit 0)","command":"cargo test","age_secs":60,"pgid":7}]}"#,
            ),
            ("git", Some("rev-parse")) => {
                assert_eq!(d, wt.as_path());
                ok("C:/wt/lane\n")
            }
            ("git", Some("status")) => ok(" M a.rs\n M b.rs\n M c.rs\n?? d.rs\n"),
            (_, Some("ingest-report")) if with_ingest.load(std::sync::atomic::Ordering::SeqCst) => {
                ok(r#"{"created":["c-1","c-2"],"skipped":0,"unverified":1}"#)
            }
            (_, Some("ingest-report")) => Ok(crate::CmdOut {
                code: Some(2),
                stdout: String::new(),
                stderr: "unknown command \"ingest-report\"".into(),
            }),
            _ => Err("not here".into()),
        }
    };
    let tp = dir.join("s1.jsonl").display().to_string();
    let hb = |id: &str| {
        Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("agent_id", Value::str(id)),
            ("agent_type", Value::str("lane-builder")),
            ("transcript_path", Value::str(tp.as_str())),
            ("tool_name", Value::str("SubagentHandback")),
            ("tool_input", Value::obj(vec![("message", Value::str("Done.\n- verified: 12 tests pass | evidence: cargo test\nverified: the file is unchanged"))])),
        ])
        .to_json()
    };
    at_run(&cfg, &dir, 1_796_896_800, "post-tool", &hb("b1"), &run);
    let t = context_of(&at(
        &cfg,
        &dir,
        1_796_896_801,
        "post-tool",
        r#"{"session_id":"s1","tool_name":"Read"}"#,
    ));
    assert!(t.contains("handed back; its report is saved at"), "{t}");
    assert!(
        t.contains("; claims from its report: 2 recorded, 1 unverified"),
        "{t}"
    );
    assert!(
        t.contains("; uncommitted in `C:/wt/lane`: 4 files (`a.rs`, `b.rs`, `c.rs`, ...)"),
        "{t}"
    );
    assert!(
        !t.contains("still running"),
        "an ended task is not shown: {t}"
    );
    let ingest = asked
        .lock()
        .unwrap()
        .iter()
        .find(|c| c.contains("ingest-report"))
        .cloned()
        .unwrap();
    assert!(
        ingest.contains("--author lane-builder-b1 --json"),
        "{ingest}"
    );
    // An older Adsertio: no claims part, no noise.
    with_ingest.store(false, std::sync::atomic::Ordering::SeqCst);
    at_run(&cfg, &dir, 1_796_896_802, "post-tool", &hb("b2"), &run);
    let t = context_of(&at(
        &cfg,
        &dir,
        1_796_896_803,
        "post-tool",
        r#"{"session_id":"s1","tool_name":"Read"}"#,
    ));
    assert!(
        t.contains("`lane-builder-b2` (lane-builder) handed back")
            && !t.contains("claims from its report"),
        "{t}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
