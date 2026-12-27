use crate::cmd_doctor::{
    read_only_of, read_only_text, short_list_lines, spend_feed_warning, NOT_OLD_STORES,
};
use crate::cmd_install::{claude_hooks_json, in_runner_cache, ps_quote, sh_quote, HOOKS};
use crate::cmd_tools::used_tools_report;
use mh_core::{config, Config};
use mh_json::Value;
use std::path::{Path, PathBuf};

fn session(id: &str, tools: &[(&str, u64)]) -> mh_core::usage::Session {
    mh_core::usage::Session {
        id: id.into(),
        backends: vec![
            mh_core::usage::BackendUse {
                name: "vigil".into(),
                tools: tools.iter().map(|(t, n)| (t.to_string(), *n)).collect(),
                ..Default::default()
            },
            mh_core::usage::BackendUse {
                name: "harness".into(),
                tools: vec![("harness_status".into(), 50)],
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

/// The owner's ask: the dozen in use, from the saved records, with
/// the setting ready to paste.
#[test]
fn used_tools_ranks_calls_and_prints_the_setting() {
    let root = Path::new("proj");
    let dir = Path::new("rec");
    let s = [
        session("2-1", &[("vigil_stale", 3), ("vigil_list", 1)]),
        session("1-1", &[("vigil_stale", 2), ("vigil_show", 4)]),
    ];
    let text = used_tools_report(root, dir, &s, 2, false);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].contains("newest 2 sessions"), "{text}");
    assert_eq!(lines[1], "      5  vigil_stale");
    assert_eq!(lines[2], "      4  vigil_show");
    assert_eq!(lines[3], "      1  vigil_list");
    assert!(!text.contains("      50  harness_status"), "{text}");
    assert_eq!(
        *lines.last().unwrap(),
        r#"{"listed_tools":["vigil_stale","vigil_show"]}"#
    );
    // The setting is what a project file accepts.
    let mut v = mh_json::parse(config::DEFAULT_JSON).unwrap();
    let setting = mh_json::parse(lines.last().unwrap()).unwrap();
    v.set("listed_tools", setting.get("listed_tools").unwrap().clone());
    assert!(Config::from_json(&v.to_json(), "t").is_ok());
    let json = mh_json::parse(&used_tools_report(root, dir, &s[..1], 12, true)).unwrap();
    assert_eq!(json.get("sessions").and_then(Value::as_i64), Some(1));
    assert_eq!(
        json.get("setting").unwrap().to_json(),
        r#"{"listed_tools":["vigil_stale","vigil_list"]}"#
    );
    // No records: said, and no setting that would hide everything.
    let text = used_tools_report(root, dir, &[], 12, false);
    assert!(text.contains("No tool calls recorded") && !text.contains("listed_tools"));
    let json = mh_json::parse(&used_tools_report(root, dir, &[], 12, true)).unwrap();
    assert!(json.get("setting").unwrap().is_null());
}

/// doctor reports what the short list lists, and each entry that
/// matches nothing, never silently.
#[test]
fn doctor_reports_the_short_list_and_names_that_match_nothing() {
    let tool = |n: &str, ro: bool| {
        mh_json::parse(&format!(
            r#"{{"name":"{n}","inputSchema":{{"type":"object"}},"annotations":{{"readOnlyHint":{ro}}}}}"#
        ))
        .unwrap()
    };
    let lists = vec![
        (
            "vigil".to_string(),
            Ok(vec![tool("vigil_stale", true), tool("vigil_kill", false)]),
        ),
        ("chisel".to_string(), Err("not found".to_string())),
    ];
    let root = Path::new("proj");
    let cfg = Config::builtin();
    let ro = read_only_of(&cfg, root, &lists);
    assert!(short_list_lines(&cfg, root, &lists, &ro).is_empty());
    let mut v = mh_json::parse(config::DEFAULT_JSON).unwrap();
    v.set(
        "listed_tools",
        mh_json::parse(r#"["vigil_kill", "vigil_stael", "chisel_*", "nobody_x"]"#).unwrap(),
    );
    let cfg = Config::from_json(&v.to_json(), "t").unwrap();
    let ro = read_only_of(&cfg, root, &lists);
    let lines = short_list_lines(&cfg, root, &lists, &ro).join("\n");
    assert!(
        lines.contains("lists 13 of the 14 tools that are on"),
        "{lines}"
    );
    assert!(
        lines.contains("vigil_stael: matches no tool that is on in vigil"),
        "{lines}"
    );
    assert!(
        lines.contains("chisel_*: chisel has not listed its tools (listing failed: not found)"),
        "{lines}"
    );
    assert!(lines.contains("nobody_x: names no backend"), "{lines}");
    assert!(
        lines.contains(
            "1 read-only tool is not listed (listed_tools), so not in the allow-list: vigil_stale"
        ),
        "{lines}"
    );
    assert!(
        !ro.allow_line().contains("vigil_stale"),
        "{}",
        ro.allow_line()
    );
}

/// A lane reviewer seeds faults with Probatio (field report of
/// 2026-12-11: "it is not on the reviewers' allowed list"). Its tools
/// are not read-only, so they stay out of the read-only line and get
/// a line and a class of their own, each with what it writes. The
/// annotations are those of the Probatio 0.12.0 build's tools/list.
#[test]
fn a_reviewer_line_adds_the_seeded_fault_tools_and_the_read_only_line_stays_honest() {
    let tool = |n: &str, ro: Option<bool>| {
        let ann = ro.map_or(String::new(), |r| {
            format!(r#","annotations":{{"readOnlyHint":{r}}}"#)
        });
        mh_json::parse(&format!(
            r#"{{"name":"{n}","inputSchema":{{"type":"object"}}{ann}}}"#
        ))
        .unwrap()
    };
    let lists = vec![(
        "probatio".to_string(),
        Ok(vec![
            tool("mutate_diff", None),
            tool("mutate_patch", None),
            tool("mutate_run", None),
            tool("mutate_tally", Some(true)),
            tool("job_status", Some(true)),
            tool("cancel_job", None),
            tool("schema", Some(true)),
        ]),
    )];
    let root = Path::new("proj");
    let cfg = Config::builtin();
    let ro = read_only_of(&cfg, root, &lists);
    let read_only = ro.allow_line();
    assert!(read_only.contains("mcp__mem-harness__probatio_job_status"));
    assert!(!read_only.contains("probatio_mutate_diff"), "{read_only}");
    let reviewer = ro.reviewer_line();
    assert!(reviewer.starts_with(&read_only), "{reviewer}");
    for n in ["mutate_diff", "mutate_patch", "cancel_job"] {
        assert!(
            reviewer.contains(&format!("mcp__mem-harness__probatio_{n}")),
            "{reviewer}"
        );
    }
    assert!(!reviewer.contains("probatio_mutate_run"), "{reviewer}");
    let text = read_only_text(&ro).join("\n");
    assert!(text.contains(&reviewer), "{text}");
    assert!(
        text.contains("#   probatio_mutate_diff: with worktree_root and targetDir: its out folder in the worktree"),
        "{text}"
    );
    let seeded = ro.seeded_value();
    assert!(seeded
        .get("probatio_mutate_patch")
        .and_then(Value::as_str)
        .is_some_and(|w| w.contains("Probatio's cache")));
    // Probatio off: no reviewer line beyond the read-only one.
    let none = read_only_of(&cfg, root, &[]);
    assert_eq!(none.reviewer_line(), none.allow_line());
    assert_eq!(read_only_text(&none).len(), 2);
}

#[test]
fn doctor_names_an_old_libellus_once_and_keeps_scratch_folders() {
    let r = |backend: &str, v: Option<&str>| mh_hooks::ready::Readiness {
        backend: backend.into(),
        cli: backend.into(),
        ready: None,
        state: "unknown".into(),
        summary: String::new(),
        fix: None,
        version: v.map(str::to_string),
        behind_commits: None,
        analysed_at: None,
        reviewer_tools: Vec::new(),
        groups_off: Vec::new(),
        health: None,
    };
    assert!(spend_feed_warning(&r("libellus", Some("1.4.1")))
        .unwrap()
        .contains("spend --stdin"));
    assert!(spend_feed_warning(&r("libellus", Some("1.5.0"))).is_none());
    assert!(spend_feed_warning(&r("libellus", None)).is_none());
    assert!(spend_feed_warning(&r("adsertio", Some("1.0.0"))).is_none());
    let cfg = Config::builtin();
    for dir in NOT_OLD_STORES {
        assert!(cfg.git_exclude.iter().any(|g| g == dir), "{dir}");
    }
    // Wikifier builds its map in the project on first use, so doctor
    // must not call that folder an old store.
    assert!(NOT_OLD_STORES.contains(&".wikifier_staging"));
    assert!(cfg.backend("wikifier").is_some_and(|b| b.storage.is_none()));
}

#[test]
fn hooks_install_wires_every_event() {
    let events: Vec<&str> = HOOKS.iter().map(|(_, _, e)| *e).collect();
    for e in mh_hooks::hook::EVENTS
        .split([',', ' '])
        .filter(|w| !w.is_empty() && *w != "or")
    {
        assert!(events.contains(&e), "{e} is not wired by install");
    }
    assert!(HOOKS.iter().any(|(k, _, _)| *k == "PostToolUse"));
    // PreToolUse must fire for edit tools, shell tools (gate waive, sigillum, protected),
    // subagent dispatch tools (per-diff reviewer gate), and harness_measure wrappers.
    assert!(HOOKS.contains(&("PreToolUse", Some(mh_hooks::hub::GATE_MATCHER), "pre-tool")));
    let cfg_json = claude_hooks_json("mem-harness");
    let pre_matcher = cfg_json
        .get("hooks")
        .and_then(|h| h.get("PreToolUse"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|e| e.get("matcher"))
        .and_then(Value::as_str)
        .unwrap_or("");
    for tool in [
        "Write",
        "Edit",
        "MultiEdit",
        "NotebookEdit",
        "Agent",
        "Task",
        "SendMessage",
    ] {
        assert!(
            pre_matcher.split('|').any(|t| t == tool),
            "Claude PreToolUse matcher missing {tool}: {pre_matcher}"
        );
    }
}

#[test]
fn runner_caches_are_told_apart_from_installs() {
    let p = |parts: &[&str]| -> PathBuf { parts.iter().collect() };
    let bin = "mem-harness";
    let plat = "mem-harness-linux-x64";
    let scope = "@iron_adamant";
    // npx caches: ~/.npm/_npx/<hash>/... and %LOCALAPPDATA%\npm-cache\_npx\...
    assert!(in_runner_cache(&p(&[
        "home",
        "u",
        ".npm",
        "_npx",
        "0a1b",
        "node_modules",
        scope,
        plat,
        bin
    ])));
    assert!(in_runner_cache(&p(&[
        "AppData",
        "Local",
        "npm-cache",
        "_NPX",
        "9f",
        "node_modules",
        scope,
        plat,
        bin
    ])));
    assert!(in_runner_cache(&p(&[
        "home",
        "u",
        ".cache",
        "pnpm",
        "dlx",
        "abc",
        "node_modules",
        scope,
        plat,
        bin
    ])));
    assert!(in_runner_cache(&p(&[
        "tmp",
        "bunx-501-@iron_adamant",
        "node_modules",
        scope,
        plat,
        bin
    ])));
    // Global installs, a project's node_modules, cargo and a release
    // archive are kept paths.
    for kept in [
        p(&[
            "usr",
            "local",
            "lib",
            "node_modules",
            scope,
            "mem-harness",
            "node_modules",
            scope,
            plat,
            bin,
        ]),
        p(&[
            "Users",
            "u",
            "AppData",
            "Roaming",
            "npm",
            "node_modules",
            scope,
            "mem-harness",
            "node_modules",
            scope,
            plat,
            bin,
        ]),
        p(&["home", "u", "proj", "node_modules", scope, plat, bin]),
        p(&["home", "u", ".cargo", "bin", bin]),
        p(&["home", "u", "dlx", bin]),
        p(&["home", "u", "my_npx_tools", bin]),
    ] {
        assert!(!in_runner_cache(&kept), "{}", kept.display());
    }
}

#[test]
fn quoting_survives_quotes_and_spaces() {
    assert_eq!(sh_quote("/a b/c"), "'/a b/c'");
    assert_eq!(sh_quote("/it's/x"), "'/it'\\''s/x'");
    assert_eq!(ps_quote("C:\\it's"), "'C:\\it''s'");
}

#[test]
fn sh_quote_round_trips_through_a_shell() {
    if cfg!(windows) {
        return;
    }
    for s in ["/it's here/x", "a\"b$c`d", "'; touch pwned; '"] {
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf %s {}", sh_quote(s)))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), s);
    }
}

#[test]
fn meta1_p2_m7_fenced_git_ro_error_matches_windows_access_is_denied() {
    assert!(crate::is_fenced_git_ro_error(
        true,
        "cannot write .git/info/exclude: Access is denied. (os error 5)"
    ));
    assert!(crate::is_fenced_git_ro_error(
        true,
        "cannot write .git/info/exclude: Operation not permitted (os error 1)"
    ));
    assert!(crate::is_fenced_git_ro_error(
        true,
        "cannot write .git/info/exclude: Permission denied (os error 13)"
    ));
    assert!(!crate::is_fenced_git_ro_error(
        false,
        "cannot write .git/info/exclude: Access is denied. (os error 5)"
    ));
    assert!(!crate::is_fenced_git_ro_error(
        true,
        "cannot write .git/info/exclude: No space left on device"
    ));
}
