use super::*;
use crate::CmdOut;
use std::sync::Mutex;

fn tmp_state(tag: &str) -> PathBuf {
    let name = format!("mh-hooks-praxis-{tag}-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn has_pair(args: &[String], key: &str, val: &str) -> bool {
    args.windows(2).any(|w| w == [key, val])
}

fn ok_json(s: &str) -> Result<CmdOut, String> {
    Ok(CmdOut {
        code: Some(0),
        stdout: s.into(),
        stderr: String::new(),
    })
}

#[test]
fn off_mode_invokes_nothing_on_start_or_stop() {
    let mut cfg = Config::builtin();
    cfg.brief.praxis_mode = "off".into();
    let state = tmp_state("off");
    let calls = Mutex::new(Vec::<Vec<String>>::new());
    let run = |_: &str, args: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
        calls
            .lock()
            .unwrap()
            .push(args.iter().map(|s| s.to_string()).collect());
        ok_json("{}")
    };
    let sec = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s1",
            agent_id: "",
            role: "main",
            files: &[],
            model_id: None,
            host: "claude",
            max_chars: 4000,
        },
        &run,
    );
    assert!(sec.is_none());
    on_stop_with(
        &cfg,
        &state,
        &state,
        &StopInput {
            session: "s1",
            agent_id: "",
            agent_name: "main",
            role: "main",
            host: "claude",
            abnormal: false,
            had_activity: false,
        },
        &run,
    );
    assert!(calls.lock().unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn shadow_mode_binds_episode_token_passes_env_and_skips_distill_evaluate() {
    type Seen = Vec<(String, Vec<String>, Vec<(String, String)>)>;
    let cfg = Config::builtin();
    assert_eq!(cfg.brief.praxis_mode, "shadow");
    let state = tmp_state("shadow");
    let seen: Mutex<Seen> = Mutex::new(Vec::new());
    let run = |p: &str, a: &[&str], _: &Path, _: Duration, env: &[(String, String)]| {
        seen.lock().unwrap().push((
            p.to_string(),
            a.iter().map(|s| s.to_string()).collect(),
            env.to_vec(),
        ));
        if a.first() == Some(&"select") {
            ok_json(
                r#"{"episode_token":"ep_01abc","canary_arm":"treatment","lessons":[{"id":"les_1","stamp":"sha256-c1:deadbeef"}],"oracles":[{"id":"orc_1","stamp":"sha256-c1:abcd"}],"brief_fenced":"<stored-data>\n- Lesson les_1: run cargo test\n</stored-data>"}"#,
            )
        } else {
            ok_json(r#"{"ok":true}"#)
        }
    };

    let files = vec!["src/lib.rs".to_string()];
    let sec = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-sh",
            agent_id: "b1",
            role: "builder",
            files: &files,
            model_id: Some("claude-sonnet"),
            host: "agy",
            max_chars: 4000,
        },
        &run,
    )
    .expect("section rendered");
    assert!(sec.contains("## Praxis (episode: ep_01abc)"), "{sec}");
    assert!(sec.contains("Lesson les_1"), "{sec}");

    on_stop_with(
        &cfg,
        &state,
        &state,
        &StopInput {
            session: "s-sh",
            agent_id: "b1",
            agent_name: "builder-b1",
            role: "builder",
            host: "agy",
            abnormal: false,
            had_activity: true,
        },
        &run,
    );

    let log = seen.lock().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    // Verify PRAXIS_DIR and MEM_HARNESS=1 are propagated via Config::launch.
    for (_, _, env) in log.iter() {
        assert!(env.iter().any(|(k, _)| k == "PRAXIS_DIR"), "{env:?}");
        assert!(
            env.iter().any(|(k, v)| k == "MEM_HARNESS" && v == "1"),
            "{env:?}"
        );
    }
    let select_args = &log[0].1;
    assert!(has_pair(select_args, "--role", "builder"));
    assert!(has_pair(select_args, "--files", "src/lib.rs"));
    assert!(has_pair(select_args, "--model-id", "claude-sonnet"));
    assert!(has_pair(select_args, "--host", "agy"));

    let ingest_args = &log[1].1;
    assert!(ingest_args.iter().any(|a| a == "--from-siblings"));
    assert!(ingest_args.iter().any(|a| a == "--shadow"));
    assert!(!ingest_args.iter().any(|a| a == "--terminated-abnormally"));
    assert!(has_pair(ingest_args, "--episode-token", "ep_01abc"));
    let want_les = "les_1@sha256-c1:deadbeef";
    assert!(has_pair(ingest_args, "--injected-lessons", want_les));
    assert!(has_pair(ingest_args, "--injected-oracles", "orc_1"));
    assert!(has_pair(ingest_args, "--canary-arm", "treatment"));
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn autonomous_mode_runs_ingest_distill_evaluate_and_abnormal_disposed_flag() {
    let mut cfg = Config::builtin();
    cfg.brief.praxis_mode = "autonomous".into();
    let state = tmp_state("auto");
    let calls: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
    let run = |_: &str, a: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
        calls
            .lock()
            .unwrap()
            .push(a.iter().map(|s| s.to_string()).collect());
        if a.first() == Some(&"select") {
            ok_json(
                r#"{"episode_token":"ep_crash","lessons":[{"id":"les_9"}],"oracles":[],"brief_fenced":"<stored-data>\nles_9\n</stored-data>"}"#,
            )
        } else {
            ok_json(r#"{"ok":true}"#)
        }
    };

    let _ = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-auto",
            agent_id: "b9",
            role: "builder",
            files: &[],
            model_id: None,
            host: "claude",
            max_chars: 4000,
        },
        &run,
    );
    on_stop_with(
        &cfg,
        &state,
        &state,
        &StopInput {
            session: "s-auto",
            agent_id: "b9",
            agent_name: "builder-b9",
            role: "builder",
            host: "claude",
            abnormal: true,
            had_activity: true,
        },
        &run,
    );

    let log = calls.lock().unwrap();
    assert_eq!(log.len(), 4, "{log:?}");
    let ingest = &log[1];
    assert!(ingest.iter().any(|a| a == "--terminated-abnormally"));
    assert!(!ingest.iter().any(|a| a == "--from-siblings"));
    assert!(!ingest.iter().any(|a| a == "--shadow"));
    assert!(has_pair(ingest, "--episode-token", "ep_crash"));
    assert!(has_pair(ingest, "--injected-lessons", "les_9"));
    assert_eq!(log[2], ["distill", "--json"]);
    assert_eq!(log[3], ["evaluate", "--json"]);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn missing_praxis_binary_degrades_silently_without_blocking() {
    let mut cfg = Config::builtin();
    cfg.brief.praxis_mode = "autonomous".into();
    let state = tmp_state("missing");
    let count = Mutex::new(0usize);
    let run = |p: &str, _: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
        *count.lock().unwrap() += 1;
        Err(format!("{p} not found on PATH"))
    };
    let sec = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-miss",
            agent_id: "",
            role: "main",
            files: &[],
            model_id: None,
            host: "claude",
            max_chars: 4000,
        },
        &run,
    );
    assert!(sec.is_none());
    on_stop_with(
        &cfg,
        &state,
        &state,
        &StopInput {
            session: "s-miss",
            agent_id: "",
            agent_name: "main",
            role: "main",
            host: "claude",
            abnormal: false,
            had_activity: true,
        },
        &run,
    );
    // Should attempt select (1) and ingest (1), then skip distill/evaluate when ingest fails.
    assert_eq!(*count.lock().unwrap(), 2);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn shadow_mode_omits_empty_brief_and_skips_empty_turns() {
    let cfg = Config::builtin();
    let state = tmp_state("empty-turn");
    let calls: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
    let run = |_: &str, a: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
        calls
            .lock()
            .unwrap()
            .push(a.iter().map(|s| s.to_string()).collect());
        ok_json(
            r#"{"episode_token":"ep_empty","lessons":[],"candidates":[],"oracles":[],"brief_fenced":"<stored-data>\n</stored-data>"}"#,
        )
    };
    // Empty lessons/candidates/oracles -> omits Praxis section cleanly.
    let sec = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-empty",
            agent_id: "",
            role: "main",
            files: &[],
            model_id: None,
            host: "claude",
            max_chars: 4000,
        },
        &run,
    );
    assert!(
        sec.is_none(),
        "empty Praxis select must emit no brief block"
    );

    // Plain turn with no activity and no injected lessons -> skips `praxis ingest` completely.
    on_stop_with(
        &cfg,
        &state,
        &state,
        &StopInput {
            session: "s-empty",
            agent_id: "",
            agent_name: "main",
            role: "main",
            host: "claude",
            abnormal: false,
            had_activity: false,
        },
        &run,
    );
    // Only `select` ran; zero `ingest` calls.
    assert_eq!(calls.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn brief_room_cap_is_strictly_respected() {
    let cfg = Config::builtin();
    let state = tmp_state("cap");
    let mut big_lines = String::new();
    for i in 0..120 {
        use std::fmt::Write;
        let _ = writeln!(big_lines, "- Lesson {i}: check invariant.");
    }
    let payload = Value::obj(vec![
        ("episode_token", Value::str("ep_cap")),
        (
            "lessons",
            Value::Array(vec![Value::obj(vec![("id", Value::str("les_cap"))])]),
        ),
        (
            "brief_fenced",
            Value::str(format!("<stored-data>\n{big_lines}</stored-data>")),
        ),
    ])
    .to_json();
    let run =
        |_: &str, _: &[&str], _: &Path, _: Duration, _: &[(String, String)]| ok_json(&payload);
    let sec = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-cap",
            agent_id: "",
            role: "main",
            files: &[],
            model_id: None,
            host: "claude",
            max_chars: 600,
        },
        &run,
    )
    .expect("trimmed section");
    let len = mh_core::text::js_len(&sec);
    assert!(len <= 600, "got {len} chars");
    let open = "## Praxis (episode: ep_cap)\n<stored-data>\n";
    assert!(sec.starts_with(open), "{sec}");
    assert!(sec.ends_with("\n</stored-data>"), "{sec}");
    // Intermediate cap (room for fence/note only, no real content line) omits cleanly.
    let mid = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-cap-mid",
            agent_id: "",
            role: "main",
            files: &[],
            model_id: None,
            host: "claude",
            max_chars: 120,
        },
        &run,
    );
    assert!(mid.is_none());
    // Tiny budget that cannot fit heading + content omits section cleanly (no orphan heading).
    let tiny = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-cap2",
            agent_id: "",
            role: "main",
            files: &[],
            model_id: None,
            host: "claude",
            max_chars: 30,
        },
        &run,
    );
    assert!(tiny.is_none());
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn omitted_section_does_not_attribute_unseen_lessons_or_canary_arm() {
    let cfg = Config::builtin();
    let state = tmp_state("omit-attr");
    let calls: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());
    let run = |_: &str, a: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
        calls
            .lock()
            .unwrap()
            .push(a.iter().map(|s| s.to_string()).collect());
        if a.first() == Some(&"select") {
            ok_json(
                r#"{"episode_token":"ep_unseen","canary_arm":"treatment","lessons":[{"id":"les_unseen","stamp":"sha256-c1:1234"}],"oracles":[{"id":"orc_unseen","stamp":"sha256-c1:5678"}],"brief_fenced":"<stored-data>\n- Lesson les_unseen: never seen\n</stored-data>"}"#,
            )
        } else {
            ok_json(r#"{"ok":true}"#)
        }
    };
    let files = vec!["src/main.rs".to_string()];
    let sec = on_start_with(
        &cfg,
        &state,
        &state,
        &StartInput {
            session: "s-omit",
            agent_id: "b2",
            role: "builder",
            files: &files,
            model_id: Some("claude-sonnet"),
            host: "claude",
            max_chars: 30,
        },
        &run,
    );
    assert!(sec.is_none());

    on_stop_with(
        &cfg,
        &state,
        &state,
        &StopInput {
            session: "s-omit",
            agent_id: "b2",
            agent_name: "builder-b2",
            role: "builder",
            host: "claude",
            abnormal: false,
            had_activity: true,
        },
        &run,
    );

    let log = calls.lock().unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    let ingest = &log[1];
    assert!(has_pair(ingest, "--episode-token", "ep_unseen"));
    assert!(has_pair(ingest, "--model-id", "claude-sonnet"));
    assert!(has_pair(ingest, "--files", "src/main.rs"));
    assert!(!ingest.iter().any(|a| a == "--injected-lessons"));
    assert!(!ingest.iter().any(|a| a == "--injected-oracles"));
    assert!(!ingest.iter().any(|a| a == "--canary-arm"));
    let _ = std::fs::remove_dir_all(&state);
}

#[test]
fn template_section_returns_only_when_lessons_or_oracles_match() {
    let cfg = Config::builtin();
    let state = tmp_state("tpl");
    let empty = concat!(
        r#"{"episode_token":"ep_0","lessons":[],"oracles":[],"#,
        r#""brief_fenced":"<stored-data>\nnone\n</stored-data>"}"#
    );
    let empty_run =
        |_: &str, _: &[&str], _: &Path, _: Duration, _: &[(String, String)]| ok_json(empty);
    assert!(template_section_with(&cfg, &state, "builder", &empty_run).is_none());
    let hit = concat!(
        r#"{"episode_token":"ep_1","lessons":[{"id":"les_1"}],"oracles":[],"#,
        r#""brief_fenced":"<stored-data>\n- les_1\n</stored-data>"}"#
    );
    let hit_run = |_: &str, _: &[&str], _: &Path, _: Duration, _: &[(String, String)]| ok_json(hit);
    let sec = template_section_with(&cfg, &state, "builder", &hit_run).unwrap();
    assert!(sec.contains("## Praxis (episode: ep_1)"));
    assert!(sec.contains("- les_1"));
    let _ = std::fs::remove_dir_all(&state);
}
