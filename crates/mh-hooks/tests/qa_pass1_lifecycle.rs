//! Pass #1 Adversarial QA regression tests for `mh-hooks` & `mh-core` (Part 2 — lifecycle):
//! - `MH-P1-4`: Zero-Reuse AGY termination reasons, `swarm fork`, `-Resume:id`/`-r:id`, `npx agy`
//! - `MH-P1-7`: Closing `</stored-data>` on budget truncation (`recall_sync`, `portable_brief`, `hook`)
//! - `MH-P1-8`: Repo `.mem-harness/harness.json` overlay unions (never wipes) global `brief.protected`

use mh_core::Config;
use mh_hooks::agy::run_agy_hook_with;
use mh_hooks::hook::{fit_reply, run_hook_with, Deps, HOOK_TEXT_MAX};
use mh_hooks::measure::load_runs;
use mh_hooks::portable_brief::{
    build_portable_markdown_brief, build_post_compact_brief, PORTABLE_MARKDOWN_MAX_CHARS,
    POST_COMPACT_MAX_CHARS,
};
use mh_hooks::ready::Readiness;
use mh_hooks::recall_sync::run_recall_sync;
use mh_hooks::CmdOut;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-p1qa-life-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn no_cmd(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<CmdOut, String> {
    Err(format!("{p} not found"))
}

fn no_feed(_: &str, _: &Path, _: Duration) -> Result<CmdOut, String> {
    Err("libellus not found".into())
}

fn is_claude_denied(out: &str) -> bool {
    mh_json::parse(out).ok().is_some_and(|v| {
        v.get("hookSpecificOutput")
            .and_then(|h| h.get("permissionDecision"))
            .and_then(Value::as_str)
            == Some("deny")
    })
}

fn count_fence_tags(text: &str) -> (usize, usize) {
    let open = text.lines().filter(|l| l.trim() == "<stored-data>").count();
    let close = text
        .lines()
        .filter(|l| l.trim() == "</stored-data>")
        .count();
    (open, close)
}

#[test]
fn mh_p1_4_zero_reuse_catches_agy_error_reasons_swarm_fork_colon_flags_and_npx_agy() {
    let dir = tmp_dir("p1-4");
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    cfg.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let harness = dir.join("_harness");
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(harness.clone()),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };

    for (id, reason) in [
        ("fail_err", "INTERNAL_ERROR"),
        ("fail_can", "CANCELLED"),
        ("fail_max", "MAX_INVOCATIONS"),
    ] {
        let stop = Value::obj(vec![
            ("conversationId", Value::str("agy-1")),
            ("hookEventName", Value::str("SubagentStop")),
            ("subagentId", Value::str(id)),
            ("subagentType", Value::str("builder")),
            ("terminationReason", Value::str(reason)),
            ("waveId", Value::str("wave-7")),
            ("generation", Value::int(2)),
            ("surgicalRound", Value::int(1)),
        ])
        .to_json();
        let _ = run_agy_hook_with(&cfg, &dir, "subagent-stop", &stop, &deps).unwrap();
    }

    let runs = load_runs(&harness);
    for id in ["fail_err", "fail_can", "fail_max"] {
        let r = runs
            .iter()
            .find(|r| r.agent_id == id)
            .expect("run recorded");
        assert_eq!(r.outcome, "failed", "{r:?}");
        assert!(!r.resumable, "{r:?}");
        assert_eq!(r.wave_id, "wave-7");
        assert_eq!(r.generation, 2);
        assert_eq!(r.surgical_round, 1);
    }

    let swarm_fork = r#"{"session_id":"s1","tool_name":"swarm","tool_input":{"action":"add","name":"b2","fork":"fail_err","brief":"try"}}"#;
    assert!(is_claude_denied(
        &run_hook_with(&cfg, &dir, "pre-tool", swarm_fork, &deps).unwrap()
    ));

    for cmd in [
        r".\nemotron-run.ps1 -Resume:fail_err",
        "agy -r:fail_can",
        "npx agy -r fail_max",
        "claude --resume:fail_err",
    ] {
        let bash = Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("cwd", Value::str(dir.to_string_lossy())),
            ("tool_name", Value::str("Bash")),
            ("tool_input", Value::obj(vec![("command", Value::str(cmd))])),
        ])
        .to_json();
        let out = run_hook_with(&cfg, &dir, "pre-tool", &bash, &deps).unwrap();
        assert!(is_claude_denied(&out), "must block `{cmd}`: {out}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p1_7_budget_truncation_always_closes_stored_data_fences() {
    let dir = tmp_dir("p1-7");
    std::fs::create_dir_all(dir.join(".swarmnotes")).unwrap();
    for i in 0..15 {
        let summary = format!(
            "Rule {i}: {}",
            "enforce strict verification invariant ".repeat(6)
        );
        std::fs::write(
            dir.join(format!(".swarmnotes/rule-{i:02}.md")),
            format!("---\nkind: constraint\nsummary: {summary}\nstatus: active\n---\nBody\n"),
        )
        .unwrap();
    }
    let mnema_dir = dir.join("mnema-home");
    std::fs::create_dir_all(&mnema_dir).unwrap();
    std::fs::write(mnema_dir.join("mnema.db"), "stub").unwrap();

    let cfg = Config::builtin();
    let long_hit = "deep architectural lesson about fence integrity ".repeat(4);
    let mnema_json = Value::obj(vec![(
        "hits",
        Value::Array(
            (0..4)
                .map(|i| {
                    Value::obj(vec![
                        ("id", Value::str(format!("01H{i}"))),
                        ("title", Value::str(format!("Hit {i}: {long_hit}"))),
                        ("status", Value::str("active")),
                    ])
                })
                .collect(),
        ),
    )])
    .to_json();
    let called = AtomicBool::new(false);
    let run_env = |_: &str, _: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
        called.store(true, Ordering::SeqCst);
        Ok(CmdOut {
            code: Some(0),
            stdout: mnema_json.clone(),
            stderr: String::new(),
        })
    };

    for budget in [150, 220, 350, 500] {
        let res = run_recall_sync(
            &cfg,
            &dir,
            "architectural fence integrity",
            budget,
            Some(&mnema_dir),
            &run_env,
        );
        if let Some(sec) = res.section {
            let (open, close) = count_fence_tags(&sec);
            assert_eq!(
                open, close,
                "recall_sync unbalanced fences at budget {budget}:\n{sec}"
            );
            assert!(mh_core::text::js_len(&sec) <= budget);
        }
    }
    assert!(called.load(Ordering::SeqCst));

    let compact = build_post_compact_brief(&cfg, &dir, "main", None, &no_cmd);
    assert!(compact.len() <= POST_COMPACT_MAX_CHARS);
    let (o1, c1) = count_fence_tags(&compact);
    assert_eq!(o1, c1, "post-compact unbalanced fences:\n{compact}");

    let md = build_portable_markdown_brief(&cfg, &dir, "main", &no_cmd);
    assert!(md.len() <= PORTABLE_MARKDOWN_MAX_CHARS);
    let (o2, c2) = count_fence_tags(&md);
    assert_eq!(o2, c2, "portable markdown unbalanced fences:\n{md}");

    let big_body = format!(
        "## Rules\n<stored-data>\n{}\n</stored-data>",
        (0..220)
            .map(|i| format!("- rule line {i}: {}", "x".repeat(60)))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let reply = Value::obj(vec![(
        "hookSpecificOutput",
        Value::obj(vec![
            ("hookEventName", Value::str("SessionStart")),
            ("additionalContext", Value::str(big_body)),
        ]),
    )])
    .to_json();
    let fitted = fit_reply(reply);
    let parsed = mh_json::parse(&fitted).unwrap();
    let ctx = parsed
        .get("hookSpecificOutput")
        .and_then(|h| h.get("additionalContext"))
        .and_then(Value::as_str)
        .unwrap();
    assert!(mh_core::text::js_len(ctx) <= HOOK_TEXT_MAX);
    let (o3, c3) = count_fence_tags(ctx);
    assert_eq!(o3, c3, "fit_reply unbalanced fences:\n{ctx}");
    assert!(o3 >= 1, "expected fenced block to remain closed");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p1_8_repo_overlay_merges_and_cannot_wipe_user_brief_protected() {
    let dir = tmp_dir("p1-8");
    let user_cfg_path = dir.join("user-harness.json");
    let repo_empty = dir.join("repo-empty");
    let repo_null = dir.join("repo-null");
    let repo_add = dir.join("repo-add");
    for r in [&repo_empty, &repo_null, &repo_add] {
        std::fs::create_dir_all(r.join(".mem-harness")).unwrap();
    }
    let mut base = mh_json::parse(mh_core::config::DEFAULT_JSON).unwrap();
    let mut brief = base.get("brief").unwrap().clone();
    brief.set(
        "protected",
        Value::Array(vec![Value::str("ci/gate/*.toml")]),
    );
    base.set("brief", brief);
    std::fs::write(&user_cfg_path, base.to_json()).unwrap();

    std::fs::write(
        repo_empty.join(".mem-harness/harness.json"),
        r#"{"brief":{"protected":[]}}"#,
    )
    .unwrap();
    std::fs::write(
        repo_null.join(".mem-harness/harness.json"),
        r#"{"brief":{"protected":null}}"#,
    )
    .unwrap();
    std::fs::write(
        repo_add.join(".mem-harness/harness.json"),
        r#"{"brief":{"protected":["extra/*.rs","ci/gate/*.toml"]}}"#,
    )
    .unwrap();

    let prev = std::env::var_os("MEM_HARNESS_CONFIG");
    std::env::set_var("MEM_HARNESS_CONFIG", &user_cfg_path);
    let cfg_empty = Config::load(&repo_empty).expect("load empty overlay");
    let cfg_null = Config::load(&repo_null).expect("load null overlay");
    let cfg_add = Config::load(&repo_add).expect("load additive overlay");
    match prev {
        Some(v) => std::env::set_var("MEM_HARNESS_CONFIG", v),
        None => std::env::remove_var("MEM_HARNESS_CONFIG"),
    }

    assert!(cfg_empty
        .brief
        .protected
        .iter()
        .any(|p| p == "ci/gate/*.toml"));
    assert!(cfg_null
        .brief
        .protected
        .iter()
        .any(|p| p == "ci/gate/*.toml"));
    assert_eq!(
        cfg_add.brief.protected,
        vec!["ci/gate/*.toml".to_string(), "extra/*.rs".to_string()]
    );

    let mut cfg_check = cfg_empty;
    cfg_check.backends.retain(|b| b.name != "hub");
    let ready = |_: &Config, _: &Path| Vec::<Readiness>::new();
    let deps = Deps {
        run: &no_cmd,
        ready: &ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_700_000_000,
    };
    let write = Value::obj(vec![
        ("session_id", Value::str("s1")),
        ("cwd", Value::str(repo_empty.to_string_lossy())),
        ("tool_name", Value::str("Write")),
        (
            "tool_input",
            Value::obj(vec![(
                "file_path",
                Value::str(repo_empty.join("ci/gate/policy.toml").to_string_lossy()),
            )]),
        ),
    ])
    .to_json();
    let out = run_hook_with(&cfg_check, &repo_empty, "pre-tool", &write, &deps).unwrap();
    assert!(
        is_claude_denied(&out),
        "must deny write to user-protected path: {out}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
