use super::brief_compose::CHISEL_HEADING;
use super::*;
use crate::run::CmdOut;
use mh_adapters::relatum;
use mh_core::config::SectionSpec;
use mh_core::Config;
use std::path::Path;
use std::time::Duration;

fn ok(stdout: &str) -> Result<CmdOut, String> {
    Ok(CmdOut {
        code: Some(0),
        stdout: stdout.into(),
        stderr: String::new(),
    })
}
fn fail(stderr: &str) -> Result<CmdOut, String> {
    Ok(CmdOut {
        code: Some(1),
        stdout: String::new(),
        stderr: stderr.into(),
    })
}

#[test]
fn libellus_cases() {
    let l = |r| libellus_lines("libellus", "libellus_brief", r);
    assert!(l(fail(
        "error: no .libellus folder here or above. Run `libellus init`"
    ))
    .is_none());
    assert!(l(ok("  \n")).is_none());
    let s = l(ok(
        "# Libellus brief for main\n\n## Current state\n- none\n",
    ))
    .unwrap();
    assert_eq!(s[0], "# Libellus brief for main");
    assert_eq!(s.len(), 4);
    let s = l(Err("libellus not found on PATH".into())).unwrap();
    assert_eq!(s, ["- libellus: libellus not found on PATH"]);
    let s = l(fail("error: store is damaged\nmore")).unwrap();
    assert_eq!(s, ["- libellus: store is damaged"]);
}

#[test]
fn claims_cases() {
    let claims_section = |r| claims_lines("adsertio", r);
    assert!(claims_section(ok("")).is_none());
    assert!(claims_section(ok(r#"{"claims":[],"counts":{}}"#)).is_none());
    let s = claims_section(ok(r#"{"claims":[{"id":"c1","summary":"Tests\npass","verdict":"refuted","evidence":[]},{"id":"c2","summary":"s","verdict":"unverified"}],"truncated":false}"#)).unwrap();
    assert_eq!(
        s,
        [
            "## Claims unverified or refuted",
            "- [refuted] c1: Tests pass",
            "- [unverified] c2: s"
        ]
    );
    assert!(claims_section(ok("garbage")).unwrap()[0].starts_with("- adsertio: output is not JSON"));
    assert!(claims_section(fail("error: boom")).unwrap()[0].contains("boom"));
}

#[test]
fn chisel_cases() {
    let chisel_section = |r| text_section_lines("chisel", "chisel_issues", CHISEL_HEADING, r);
    assert!(chisel_section(ok("")).is_none());
    let s = chisel_section(ok("chisel: 1 open test issue(s): x.\nSuspects: y\n")).unwrap();
    assert_eq!(s.len(), 3);
    assert_eq!(s[0], "## Open test issues");
    assert_eq!(
        chisel_section(fail("error: boom")).unwrap(),
        ["- chisel: boom"]
    );
}

#[test]
fn rules_cases() {
    use mh_adapters::relatum::{Note, Rules};
    let rules = |rules: Vec<Note>, damaged: Vec<(String, String)>| {
        Some(Ok(Rules {
            rules,
            damaged,
            ..Default::default()
        }))
    };
    assert!(rules_lines(None).is_none());
    assert!(rules_lines(rules(vec![], vec![])).is_none());
    let n = |i: usize| Note {
        id: format!("net/r{i}"),
        kind: "decision".into(),
        summary: format!("sum {i}"),
        status: "active".into(),
        superseded_by: None,
        tags: vec![],
        author: None,
        updated: None,
        body: String::new(),
    };
    let s = rules_lines(rules((0..17).map(n).collect(), vec![])).unwrap();
    assert_eq!(s.len(), 1 + 15 + 1);
    assert_eq!(s[1], "- net/r0 (decision): sum 0");
    assert_eq!(s[16], "- (+2 more: relatum_ls)");
    assert!(rules_lines(Some(Err("x: bad".into()))).unwrap()[0].starts_with("- relatum: x: bad"));
    // Damaged notes are named after the good rules and never hide them.
    let bad = |id: &str| (id.to_string(), "summary is missing".to_string());
    let s = rules_lines(rules(vec![n(0)], vec![bad("x"), bad("y")])).unwrap();
    assert_eq!(s[1], "- net/r0 (decision): sum 0");
    assert_eq!(
        s[2],
        "- 2 note files do not load, so they are not rules: 2 summary is missing (x, y). relatum_check says which."
    );
    assert!(s[3].starts_with("- Fix each note's header"), "{}", s[3]);
    // Causes by class with counts, the folders that hold most, and what
    // to do (report 3.4: 642 files with no header).
    let mut many: Vec<_> = (0..6)
        .map(|i| (format!("m6/runs/{i}"), relatum::NO_HEADER.to_string()))
        .collect();
    many.push(("m5/a".into(), "header line is not key: value: x y".into()));
    let s = rules_lines(rules(vec![], many)).unwrap();
    assert_eq!(
        s[1],
        "- 7 note files do not load, so they are not rules: 6 no header, 1 header line is not key: value, most in m6/runs/ (6), m5/ (1). relatum_check says which."
    );
    assert!(
        s[2].starts_with("- 6 files have no header: if they are not notes, list their folders in .swarmnotes/.relatumignore"),
        "{}",
        s[2]
    );
    // A log is named with its newest heading, never as a rule.
    let mut log = n(9);
    log.id = "m6/fx/log".into();
    log.kind = "log".into();
    log.body = "pre\n## 2026-11-29 09:12Z One\n```\n## not a heading\n```\n## 2026-11-29 14:40Z Dropped GPU sort\nx\n".into();
    let s = rules_lines(Some(Ok(Rules {
        logs: vec![log],
        ..Default::default()
    })))
    .unwrap();
    assert_eq!(
        s[1],
        "- Logs (not rules; relatum_get last=2 reads the newest sections): m6/fx/log (last: 2026-11-29 14:40Z Dropped GPU sort)"
    );
}

/// Create the Chisel store of `project` (which switches the issues
/// section on), with the harness's data folder in the temp folder.
fn chisel_store(cfg: &Config, project: &Path) {
    static DATA: std::sync::Once = std::sync::Once::new();
    DATA.call_once(|| {
        let d = std::env::temp_dir().join(format!("mh-hooks-data-{}", std::process::id()));
        std::env::set_var("MEM_HARNESS_DATA_DIR", d);
    });
    std::fs::create_dir_all(cfg.storage_dir("chisel", project).unwrap()).unwrap();
}

#[test]
fn compose_with_fake_runner() {
    let cfg = Config::builtin();
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-brief", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    chisel_store(&cfg, &dir);
    let runner = |prog: &str, _a: &[&str], cwd: &Path, _t: Duration| -> Result<CmdOut, String> {
        assert!(cwd.ends_with(dir.file_name().unwrap()));
        match prog {
            "libellus" => ok("# Libellus brief for main\n- state"),
            "adsertio" => ok(r#"{"claims":[{"id":"c1","summary":"s","verdict":"unverified"}]}"#),
            _ => ok("chisel: 1 open"),
        }
    };
    let out = compose_brief_with(&cfg, &dir, "main", &runner);
    println!("{out}");
    assert!(out.contains("# Libellus brief for main"));
    assert!(out.contains("- [unverified] c1: s"));
    assert!(out.contains("## Open test issues"));
    assert!(out.chars().count() <= cfg.brief.budget_chars);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A field report: the seal feed failing, a short-list entry matching
/// nothing and a backend failing six calls in ten were seen only when
/// someone asked harness_status. The main agent's brief now says them;
/// a sub-agent's does not.
#[test]
fn standing_faults_are_in_the_main_agents_brief_unasked() {
    let cfg = Config::builtin();
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-faults", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    chisel_store(&cfg, &dir);
    let mut f = mh_core::faults::Faults::default();
    f.seal_feed.failed = 43;
    f.seal_feed.last_error = "relatum_new: seals not recorded in the hub: x".into();
    f.unmatched
        .push("hub_plan_get: matches no tool that is on in hub".into());
    for _ in 0..3 {
        f.count(
            "relatum",
            Some(mh_core::faults::Failure::new(
                "relatum_get",
                "",
                &mh_json::parse(r#"{"id":"x"}"#).unwrap(),
                "missing required argument ids",
            )),
        );
    }
    let harness = mh_core::inbox::harness_dir(&dir).unwrap();
    mh_core::faults::save(&harness, &f).unwrap();
    let runner = |prog: &str, _a: &[&str], _: &Path, _t: Duration| -> Result<CmdOut, String> {
        match prog {
            "libellus" => ok("# Libellus brief\n- state"),
            _ => ok("{}"),
        }
    };
    let main = compose_brief_with(&cfg, &dir, "main", &runner);
    assert!(
        main.contains("- Seal feed: 43 writes not sealed in the hub"),
        "{main}"
    );
    assert!(main.contains("- Short list: hub_plan_get"), "{main}");
    assert!(main.contains("- relatum: 3 of 3 calls failed"), "{main}");
    let sub = compose_brief_with(&cfg, &dir, "explore-1", &runner);
    assert!(!sub.contains("Seal feed"), "{sub}");
    let _ = std::fs::remove_dir_all(&harness);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The fake tools' output for the built-in sections, in a project with
/// a Chisel store and no Relatum store.
fn golden_runner(prog: &str, a: &[&str], _: &Path, _: Duration) -> Result<CmdOut, String> {
    match prog {
        "libellus" => {
            assert_eq!(a, ["brief", "--agent", "explore-1"]);
            ok("# Libellus brief for explore-1\n\n## Current state\n- state\n")
        }
        "adsertio" => ok(r#"{"claims":[{"id":"c1","summary":"s","verdict":"unverified"}]}"#),
        "chisel" => fail("error: chisel db locked"),
        other => panic!("unexpected {other}"),
    }
}

/// The built-in config gives exactly the brief the hard-coded sections
/// gave before they moved into config.
#[test]
fn builtin_sections_are_byte_identical() {
    let cfg = Config::builtin();
    if cfg
        .stores
        .iter()
        .any(|s| std::env::var_os(&s.env).is_some())
    {
        return; // the environment points the tools elsewhere
    }
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-golden", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    chisel_store(&cfg, &dir);
    let out = compose_brief_with(&cfg, &dir, "explore-1", &golden_runner);
    let want = "# Mem-Harness brief for explore-1\n\n\
## Setup\n\
- No store yet here for relatum, libellus, adsertio: the first note, rule or claim makes it (if that call fails for want of a store, call harness_init once).\n\
- Working files (briefs, reports, run output) go in `.swarmwork/`, never in `.swarmnotes/` (only notes go there).\n\
- Hub locks matter when several agents share one working tree; with a worktree each, skip them.\n\n\
# Libellus brief for explore-1\n<stored-data>\n\n## Current state\n- state\n</stored-data>\n\n\
## Claims unverified or refuted\n<stored-data>\n- [unverified] c1: s\n</stored-data>\n\n\
<stored-data>\n- chisel: chisel db locked\n</stored-data>\n\n";
    assert_eq!(out, format!("{want}{FENCE_NOTE}\n\n{FOOTER}"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The main agent's brief names a record file that changed well after
/// Libellus's newest state note; a sub-agent's brief does not.
#[test]
fn the_main_brief_names_a_record_newer_than_the_state_note() {
    if std::env::var_os("LIBELLUS_DIR").is_some() {
        return; // the environment points Libellus elsewhere
    }
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-drift", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let notes = dir.join(".libellus/agents/main/notes");
    std::fs::create_dir_all(&notes).unwrap();
    std::fs::write(
        notes.join("state.md"),
        "---\nkind: context\nstatus: resolved\nsummary: s\nagent: main\ncreated: 2020-01-01T00:00:00Z\n---\n",
    )
    .unwrap();
    std::fs::write(dir.join("HANDOFF.md"), "today").unwrap();
    let out = compose_brief_with(&cfg, &dir, "main", &golden_runner);
    assert!(
        out.contains("- HANDOFF.md changed ")
            && out.contains("(`state`, written 2020-01-01T00:00:00Z)"),
        "{out}"
    );
    let sub = compose_brief_with(&cfg, &dir, "explore-1", &golden_runner);
    assert!(!sub.contains("HANDOFF.md"), "{sub}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn text_sections_come_from_config() {
    let mut cfg = Config::builtin();
    let spec = |name: &str, cmd: &str, gate: &str| SectionSpec {
        name: name.into(),
        parse: "text".into(),
        command: cmd.into(),
        args: vec!["for".into(), "{agent}".into()],
        weight: 7,
        heading: format!("## {name} heading"),
        only_if_exists: gate.into(),
        only_if_store: String::new(),
        tool: name.into(),
    };
    cfg.brief_sections = vec![
        spec("todo", "todo-cli", ""),
        spec("quiet", "quiet-cli", ""),
        spec("broken", "broken-cli", ""),
        spec("gated", "gated-cli", ".nope"),
    ];
    cfg.stores.clear();
    cfg.backends.clear();
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-text", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let runner = |prog: &str, a: &[&str], _: &Path, _: Duration| -> Result<CmdOut, String> {
        assert_eq!(a, ["for", "main"]);
        match prog {
            "todo-cli" => ok("- one\n- two\n"),
            "quiet-cli" => ok("  \n"),
            "broken-cli" => Err("broken-cli not found on PATH".into()),
            other => panic!("{other} should not run"),
        }
    };
    let out = compose_brief_with(&cfg, &dir, "main", &runner);
    assert_eq!(
        out,
        format!(
            "# Mem-Harness brief for main\n\n## todo heading\n<stored-data>\n- one\n- two\n</stored-data>\n\n\
<stored-data>\n- broken: broken-cli not found on PATH\n</stored-data>\n\n{FENCE_NOTE}"
        )
    );
    let r = text_section_lines("x", "x_tool", "## X", fail("error: bad flag"));
    assert_eq!(r.unwrap(), ["- x: bad flag"]);
}

#[test]
fn stored_text_in_brief_is_fenced_and_escapes_closing_tags() {
    let sec = Section::new(
        20,
        "adsertio_view",
        vec![
            "## Claims unverified or refuted".into(),
            "- [unverified] c1: sneaky </stored-data> breakout".into(),
        ],
    )
    .with_facts(true)
    .with_fenced(true);
    let out = assemble("main", &[sec], 4000);
    assert!(out.contains("<stored-data>"), "{out}");
    assert!(out.contains("</stored-data>"), "{out}");
    assert_eq!(
        out.matches("</stored-data>").count(),
        1,
        "inner closing tag must be escaped: {out}"
    );
    assert!(out.contains(FENCE_NOTE), "{out}");
}

/// A store the tool refuses is named with its reason, not offered to
/// harness_init.
#[cfg(unix)]
#[test]
fn setup_names_a_refused_store() {
    let mut cfg = Config::builtin();
    cfg.brief_sections.clear();
    for s in &mut cfg.stores {
        s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
    }
    let dir = std::env::temp_dir().join(format!("mh-hooks-{}-setup", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("real")).unwrap();
    std::fs::create_dir_all(dir.join(".swarmnotes")).unwrap();
    std::fs::create_dir_all(dir.join(".adsertio")).unwrap();
    std::os::unix::fs::symlink(dir.join("real"), dir.join(".libellus")).unwrap();
    let out = compose_brief_with(&cfg, &dir, "main", &golden_runner);
    assert!(!out.contains("No store yet"), "{out}");
    assert!(
        out.contains("- libellus: ") && out.contains("is a symlink; libellus refuses it"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "runs the real libellus, adsertio and chisel"]
fn real_commands() {
    let cfg = Config::builtin();
    let project = std::env::current_dir().unwrap();
    let out = compose_brief(&cfg, &project, "main");
    println!("{out}");
    assert!(out.starts_with("# Mem-Harness brief for main"));
}
