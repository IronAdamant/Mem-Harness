use super::tests_core::*;
use super::tests_quiet::*;
use super::*;
use std::time::Duration;
pub(super) fn hub_cmd(p: &str, a: &[&str], _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
    let ok = |s: &str| {
        Ok(crate::CmdOut {
            code: Some(0),
            stdout: s.into(),
            stderr: String::new(),
        })
    };
    if p != "coordinationhub" {
        return Err(format!("{p} not found on PATH"));
    }
    match a.first().copied() {
        Some("register") => ok(r#"{"registered":false,"reason":"max_agents_reached"}"#),
        Some("plan") => ok(
            r#"{"objective":"ship 2.0","next_step":null,"superseded":[{"slug":"old","paths":["src/old"],"replaced_by":"file:src/new","reason":"rewritten"}],"plan_stamp":"sha256-c1:ab"}"#,
        ),
        Some("gate") if a.last().is_some_and(|p| p.replace('\\', "/").contains("/src/old/")) => {
            Ok(crate::CmdOut {
                code: Some(1),
                stdout: r#"{"allow":false,"reason":"src/old/a.rs: paused: do not resume; replaced by file:src/new (rewritten)","superseded":"old"}"#.into(),
                stderr: String::new(),
            })
        }
        Some("gate") => ok(r#"{"allow":true}"#),
        Some("seals") if a.contains(&"open") => ok(
            r#"{"seals":[{"ref":"note:main/cache","stamp":"sha256-c1:aa","owner":"main","state":"open","delivers":[],"updated_at":2.0},{"ref":"rule:_shared/x","stamp":"sha256-c1:bb","owner":"builder-1234abcd","state":"open","delivers":[],"updated_at":1.0}]}"#,
        ),
        _ => Err("unexpected".into()),
    }
}

pub(super) fn hub_hook(cfg: &Config, dir: &Path, event: &str, stdin: &str) -> String {
    let ready = |_: &Config, _: &Path| Vec::new();
    let deps = Deps {
        run: &hub_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_000_000,
    };
    run_hook_with(cfg, dir, event, stdin, &deps).unwrap()
}

pub(super) fn hub_cfg() -> Config {
    let mut cfg = Config::builtin();
    cfg.brief.command_timeout_s = 1;
    cfg.brief_sections.retain(|s| s.parse.starts_with("hub-"));
    // The test has no hub store folder; the sections run anyway.
    for s in &mut cfg.brief_sections {
        s.only_if_store.clear();
    }
    cfg
}

/// PreToolUse: an edit under a superseded area is denied with the hub's
/// reason; one elsewhere is allowed; other tools are not asked about.
#[test]
fn pre_tool_passes_the_hubs_deny_through() {
    let (_, dir) = cfg_project();
    let cfg = hub_cfg();
    let deny = hub_hook(
        &cfg,
        &dir,
        "pre-tool",
        r#"{"session_id":"s","agent_id":"agent-1234abcd","agent_type":"builder","tool_name":"Edit","tool_input":{"file_path":"/p/src/old/a.rs"}}"#,
    );
    let v = parse(&deny);
    let o = v.get("hookSpecificOutput").unwrap();
    assert_eq!(
        o.get("hookEventName").and_then(Value::as_str),
        Some("PreToolUse")
    );
    assert_eq!(
        o.get("permissionDecision").and_then(Value::as_str),
        Some("deny")
    );
    assert!(o
        .get("permissionDecisionReason")
        .and_then(Value::as_str)
        .unwrap()
        .contains("paused: do not resume"));
    let allow =
        r#"{"session_id":"s","tool_name":"Write","tool_input":{"file_path":"/p/src/new/a.rs"}}"#;
    assert_eq!(hub_hook(&cfg, &dir, "pre-tool", allow), "{}");
    assert_eq!(
        hub_hook(&cfg, &dir, "pre-tool", r#"{"tool_name":"Read"}"#),
        "{}"
    );
}

/// Session start registers main as the root agent and says so when the
/// hub refuses; the plan section is in the brief, and only a
/// sub-agent's brief carries the pre-flight line.
#[test]
fn session_start_registers_main_and_briefs_carry_the_plan() {
    let (_, dir) = cfg_project();
    let cfg = hub_cfg();
    let start = hub_hook(
        &cfg,
        &dir,
        "session-start",
        r#"{"session_id":"s","source":"startup"}"#,
    );
    let text = parse(&start)
        .get("hookSpecificOutput")
        .unwrap()
        .get("additionalContext")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    assert!(text.contains("## Setup"), "{text}");
    assert!(
        text.contains("- hub: main is not registered as the root agent, so it cannot set the plan: the hub refused (max_agents_reached)"),
        "{text}"
    );
    assert!(
        text.contains("## Plan (CoordinationHub)\n<stored-data>\n- Objective: ship 2.0\n- Next step: (not set)\n- Superseded old: `src/old`; replaced by file:src/new (rewritten). Paused: do not resume.\n- Plan stamp: sha256-c1:ab\n</stored-data>"),
        "{text}"
    );
    assert!(!text.contains("Before acting"), "{text}");
    assert!(
        text.contains("## Open work (CoordinationHub)\n<stored-data>\n- Open work: 2 open (`note:main/cache` (main), `rule:_shared/x` (builder-1234abcd))\n</stored-data>"),
        "{text}"
    );
    let sub = hub_hook(
        &cfg,
        &dir,
        "subagent-start",
        r#"{"session_id":"s","agent_id":"agent-1234abcd","agent_type":"builder"}"#,
    );
    assert!(
        sub.contains("- Before acting: restate the objective"),
        "{sub}"
    );
    assert!(
        !sub.contains("is not registered"),
        "only session start registers"
    );
}

/// A sub-agent's SubagentHandback report is saved at once, its closing
/// text is not saved again at its stop, the stop check reads the report,
/// and the lead hears where it is with the agent's claim count. Without
/// SubagentHandback, the final message is saved at the stop.
#[test]
fn hand_backs_are_saved_and_named_to_the_lead() {
    let (mut cfg, _) = cfg_project();
    cfg.brief.quiet_minutes = 0;
    for s in &mut cfg.stores {
        s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
    }
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-handback", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".adsertio").join("claims")).unwrap();
    let claim = |id: &str, author: &str, ev: &str| {
        std::fs::write(
            dir.join(".adsertio").join("claims").join(format!("{id}.md")),
            format!("---\nsummary: s\nauthor: {author}\ncreated: 2026-12-09T10:00:00Z\nevidence: [{ev}]\n---\n"),
        )
        .unwrap();
    };
    claim("c1", "lane-builder-b1", "chisel:x#test:t");
    claim("c2", "lane-builder-b1", "");
    claim("c3", "main", "chisel:x#test:t");
    let hb = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("agent_id", Value::str("b1")),
        ("agent_type", Value::str("lane-builder")),
        ("tool_name", Value::str("SubagentHandback")),
        (
            "tool_input",
            Value::obj(vec![("message", Value::str("Done: x\nClaims: c1, c2"))]),
        ),
    ]);
    at(&cfg, &dir, 1_765_275_000, "post-tool", &hb.to_json());
    let folder = dir.join(crate::handback::DIR);
    let files: Vec<_> = std::fs::read_dir(&folder)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    let index = folder.join(crate::handback::INDEX);
    let files: Vec<_> = files.into_iter().filter(|f| *f != index).collect();
    assert_eq!(files.len(), 1, "{files:?}");
    // One header line, then the report; who and when are in the index too.
    let saved = std::fs::read_to_string(&files[0]).unwrap();
    assert_eq!(saved, "Handed back by `lane-builder-b1` (lane-builder) at 2025-12-09T10:10:00Z, from its SubagentHandback report.\nDone: x\nClaims: c1, c2\n");
    assert_eq!(
        crate::handback::text_of(&files[0]).unwrap(),
        "Done: x\nClaims: c1, c2"
    );
    let idx = std::fs::read_to_string(&index).unwrap();
    let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        idx,
        format!("file\ttime\tagent\ttype\tagent id\tdescription\tfrom\n{name}\t2025-12-09T10:10:00Z\tlane-builder-b1\tlane-builder\tb1\t\tits SubagentHandback report\n")
    );
    // The stop: closing text only; nothing more is saved, and the
    // builder is not asked for Claims (the report has them).
    let stop = r#"{"session_id":"s1","agent_id":"b1","agent_type":"lane-builder","last_assistant_message":"Handed back."}"#;
    assert_eq!(at(&cfg, &dir, 1_765_275_001, "subagent-stop", stop), "{}");
    let count = || md_files(&folder).len();
    assert_eq!(count(), 1);
    let t = context_of(&at(
        &cfg,
        &dir,
        1_765_275_002,
        "post-tool",
        r#"{"session_id":"s1","tool_name":"Read"}"#,
    ));
    assert!(t.contains("`lane-builder-b1` (lane-builder) handed back; its report is saved at `.swarmwork/handbacks/"), "{t}");
    assert!(t.contains("claims by it: 2, 1 with evidence"), "{t}");
    // No SubagentHandback: the final message, at the stop.
    let stop = r#"{"session_id":"s1","agent_id":"e1","agent_type":"Explore","last_assistant_message":"Found it in a.rs."}"#;
    at(&cfg, &dir, 1_765_275_003, "subagent-stop", stop);
    assert_eq!(count(), 2);
    let t = context_of(&at(
        &cfg,
        &dir,
        1_765_275_004,
        "prompt-submit",
        r#"{"session_id":"s1"}"#,
    ));
    assert!(
        t.contains("`explore-e1` (Explore) handed back") && t.contains("claims by it: none"),
        "{t}"
    );
    // Off: nothing saved.
    cfg.brief.save_handbacks = false;
    let stop = r#"{"session_id":"s1","agent_id":"e2","agent_type":"Explore","last_assistant_message":"More."}"#;
    at(&cfg, &dir, 1_765_275_005, "subagent-stop", stop);
    assert_eq!(count(), 2);
    // Pruned by count, and the index loses the lines of removed files.
    cfg.brief.save_handbacks = true;
    cfg.brief.handbacks_keep = 2;
    at(&cfg, &dir, 1_765_275_006, "subagent-stop", stop);
    let names = md_files(&folder);
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(
        names[1].ends_with("-handed-back-explore-e2.md"),
        "{names:?}"
    );
    let idx = std::fs::read_to_string(folder.join(crate::handback::INDEX)).unwrap();
    let listed: Vec<&str> = idx
        .lines()
        .skip(1)
        .map(|l| l.split('\t').next().unwrap())
        .collect();
    assert_eq!(listed, names, "{idx}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The hand-back files in a folder, sorted (not the index).
pub(super) fn md_files(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".md"))
        .collect();
    names.sort();
    names
}

/// Report of 2026-12-10 item 2 and 2026-12-11 item 3: a sub-agent that
/// ends its turn to wait on its own build ("Waiting for the build's
/// notification.") has not handed back. With records shaped as a real
/// lane builder's: the waiting stop saves no file, tells the lead
/// nothing and asks the builder nothing; the stop after the build's
/// notification saves the one file, named by the agent's description,
/// and the lead's line names it. With the host's `background_tasks`
/// list, the list decides.
#[test]
fn a_stop_to_wait_on_its_own_build_is_not_a_hand_back() {
    use crate::background::tests::{BUILD, BUILD_DONE, BUILD_STARTED, WAITING};
    let (mut cfg, _) = cfg_project();
    cfg.brief.quiet_minutes = 5;
    for s in &mut cfg.stores {
        s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
    }
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-interim", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let subs = dir.join("s1").join("subagents");
    std::fs::create_dir_all(&subs).unwrap();
    std::fs::write(
        subs.join("agent-a445c137.meta.json"),
        r#"{"agentType":"lane-builder","description":"Skin widths, build item 2","spawnDepth":1}"#,
    )
    .unwrap();
    let record = subs.join("agent-a445c137.jsonl");
    let prompt = r#"{"type":"user","message":{"role":"user","content":"Build item 2."}}"#;
    let edit = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"e1","name":"Edit","input":{"file_path":"src/a.rs"}}]}}"#;
    let write = |ls: &[&str]| std::fs::write(&record, ls.join("\n") + "\n").unwrap();
    let stop = |last: &str, extra: &str| {
        format!(
            r#"{{"session_id":"s1","agent_id":"a445c137","agent_type":"lane-builder","transcript_path":{:?},"last_assistant_message":{last:?}{extra}}}"#,
            dir.join("s1.jsonl").display().to_string()
        )
    };
    let folder = dir.join(crate::handback::DIR);
    let files = || {
        if folder.exists() {
            md_files(&folder)
        } else {
            Vec::new()
        }
    };
    let lead = |t: u64| {
        context_of(&at(
            &cfg,
            &dir,
            t,
            "post-tool",
            r#"{"session_id":"s1","tool_name":"Read"}"#,
        ))
    };
    at(
        &cfg,
        &dir,
        1_796_896_000,
        "subagent-start",
        r#"{"session_id":"s1","agent_id":"a445c137","agent_type":"lane-builder"}"#,
    );
    write(&[prompt, edit, BUILD, BUILD_STARTED, WAITING]);
    let waiting = stop("Waiting for the build's notification.", "");
    assert_eq!(
        at(&cfg, &dir, 1_796_896_803, "subagent-stop", &waiting),
        "{}"
    );
    assert_eq!(
        at(&cfg, &dir, 1_796_896_900, "subagent-stop", &waiting),
        "{}"
    );
    assert!(files().is_empty(), "{:?}", files());
    // The lead hears once that it paused, never that it handed back.
    let t = lead(1_796_896_901);
    assert!(
        t.contains("- `lane-builder-a445c137` (lane-builder, \"Skin widths, build item 2\") paused, waiting on its own background run (bwhbz6krd): it has not handed back")
            && !t.contains("handed back;"),
        "{t}"
    );
    assert_eq!(t.matches("paused").count(), 1, "{t}");
    assert_eq!(lead(1_796_896_902), "", "said once");
    let state = dir.join("_state");
    assert_eq!(
        crate::quiet::start_of(&state, "s1", "a445c137"),
        Some(1_796_896_000),
        "its start is kept for the final stop"
    );
    // The build reports; the agent hands back in its final message.
    write(&[prompt, edit, BUILD, BUILD_STARTED, WAITING, BUILD_DONE]);
    let report = "Done: item 2 built.\nClaims: c1\nUntested: 0";
    at(
        &cfg,
        &dir,
        1_796_897_400,
        "subagent-stop",
        &stop(report, ""),
    );
    let names = files();
    assert_eq!(
        names,
        ["20261210T101000Z-handed-back-skin-widths-build-item-2.md"]
    );
    assert_eq!(
        std::fs::read_to_string(folder.join(&names[0])).unwrap(),
        format!("Handed back by `lane-builder-a445c137` (lane-builder, \"Skin widths, build item 2\") at 2026-12-10T10:10:00Z, from its final message.\n{report}\n")
    );
    let t = lead(1_796_897_401);
    assert!(
        t.contains("- `lane-builder-a445c137` (lane-builder, \"Skin widths, build item 2\") handed back; its report is saved at `.swarmwork/handbacks/20261210T101000Z-handed-back-skin-widths-build-item-2.md`"),
        "{t}"
    );
    // The host's list says the build still runs, though the record has
    // its notification: interim. Not running: final.
    write(&[prompt, BUILD, BUILD_STARTED, WAITING, BUILD_DONE]);
    let running = r#","background_tasks":[{"id":"bwhbz6krd","type":"local_bash","status":"running"},{"id":"a445c137","type":"subagent","status":"running"}]"#;
    at(
        &cfg,
        &dir,
        1_796_897_500,
        "subagent-stop",
        &stop("Waiting again.", running),
    );
    assert_eq!(files().len(), 1);
    let ended = running.replacen("running", "completed", 1);
    at(
        &cfg,
        &dir,
        1_796_897_600,
        "subagent-stop",
        &stop("Final words.", &ended),
    );
    assert_eq!(files().len(), 2);
    // A SubagentHandback call ends the run, whatever still runs.
    let hb = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"h1","name":"SubagentHandback","input":{"message":"Report: stopped the batch."}}]}}"#;
    write(&[prompt, BUILD, BUILD_STARTED, hb]);
    at(
        &cfg,
        &dir,
        1_796_897_700,
        "subagent-stop",
        &stop("Handed back.", running),
    );
    let names = files();
    assert_eq!(names.len(), 3, "{names:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A description becomes a file-name slug: lower-case ASCII words, at
/// most 60 characters, cut at a word end; nothing left falls back to
/// the agent's name.
#[test]
fn hand_back_names_are_slugs_of_the_description() {
    use crate::handback::slug;
    assert_eq!(
        slug("Skin widths, build item 2"),
        "skin-widths-build-item-2"
    );
    assert_eq!(
        slug("  M3 lane: P4 joints + A4 ragdolls "),
        "m3-lane-p4-joints-a4-ragdolls"
    );
    assert_eq!(slug("Ã‰tÃ© Ã¼"), "t");
    assert_eq!(slug("Ã¼"), "");
    let long = slug(&"word ".repeat(30));
    assert!(
        long.len() <= 60 && long.ends_with("word") && !long.ends_with('-'),
        "{long}"
    );
    assert_eq!(slug(&"x".repeat(80)).len(), 60);
}
