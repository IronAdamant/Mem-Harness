//! Meta-Review #2 tool-name & arg-key normalization + wrapper depth fail-closed
//! regressions for `mh-hooks` (`MR2-L-2`, `MR2-L-3`) on BOTH AGY and Claude hosts.

use mh_core::Config;
use mh_hooks::agy::run_agy_hook_with;
use mh_hooks::hook::{run_hook_with, Deps};
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn tmp_repo(tag: &str) -> PathBuf {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("mh-mr2-norm-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::create_dir_all(dir.join(".sigillum")).unwrap();
    std::fs::create_dir_all(dir.join("specs")).unwrap();
    let spec_bytes = b"# Auth spec\n";
    std::fs::write(dir.join("specs/auth.spec.md"), spec_bytes).unwrap();
    let stamp = mh_core::velum::stamp::hash(spec_bytes, mh_core::velum::stamp::Scheme::C1).unwrap();
    std::fs::write(
        dir.join(".sigillum/spec-lock.manifest"),
        format!("# sigillum-spec-lock-v1\n{stamp}  specs/auth.spec.md\n"),
    )
    .unwrap();
    dir
}

fn no_run(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<mh_hooks::CmdOut, String> {
    Err(format!("{p} disabled in test"))
}

fn no_ready(_: &Config, _: &Path) -> Vec<mh_hooks::ready::Readiness> {
    Vec::new()
}

fn no_feed(_: &str, _: &Path, _: Duration) -> Result<mh_hooks::CmdOut, String> {
    Err("feed disabled".into())
}

fn make_deps(dir: &Path) -> Deps<'static> {
    Deps {
        run: &no_run,
        ready: &no_ready,
        harness: Some(dir.join("_harness")),
        state: dir.join("_state"),
        feed: &no_feed,
        now: 1_760_000_000,
    }
}

fn is_claude_denied(out: &str) -> bool {
    mh_json::parse(out.trim())
        .ok()
        .and_then(|v| {
            v.get("hookSpecificOutput")?
                .get("permissionDecision")?
                .as_str()
                .map(|s| s == "deny")
        })
        .unwrap_or(false)
}

fn is_agy_denied(out: &str) -> bool {
    mh_json::parse(out.trim())
        .ok()
        .and_then(|v| v.get("decision")?.as_str().map(|s| s == "deny"))
        .unwrap_or(false)
}

fn run_both_hosts(
    cfg: &Config,
    repo: &Path,
    deps: &Deps,
    tool_name: &str,
    args: Value,
    subagent: bool,
) -> (bool, bool) {
    let mut agy = vec![
        ("conversationId", Value::str("mr2-norm")),
        ("hookEventName", Value::str("PreToolUse")),
        ("cwd", Value::str(repo.to_string_lossy())),
        (
            "toolCall",
            Value::obj(vec![
                ("name", Value::str(tool_name)),
                ("args", args.clone()),
            ]),
        ),
    ];
    let mut claude = vec![
        ("session_id", Value::str("mr2-norm")),
        ("cwd", Value::str(repo.to_string_lossy())),
        ("tool_name", Value::str(tool_name)),
        ("tool_input", args),
    ];
    if subagent {
        agy.push(("subagentId", Value::str("sub-2")));
        agy.push(("subagentType", Value::str("builder")));
        claude.push(("agent_id", Value::str("sub-2")));
        claude.push(("agent_type", Value::str("builder")));
    }
    let agy_out =
        run_agy_hook_with(cfg, repo, "pre-tool", &Value::obj(agy).to_json(), deps).unwrap();
    let claude_out =
        run_hook_with(cfg, repo, "pre-tool", &Value::obj(claude).to_json(), deps).unwrap();
    (is_agy_denied(&agy_out), is_claude_denied(&claude_out))
}

#[test]
fn mr2_l2_blocks_camel_kebab_capitalized_and_depth4_wrappers_on_both_hosts() {
    let repo = tmp_repo("l2");
    let cfg = Config::builtin();
    let deps = make_deps(&repo);

    let subagent_cases: Vec<(&str, Value)> = vec![
        (
            "HarnessCall",
            Value::obj(vec![("tool", Value::str("legatus_dispatch"))]),
        ),
        (
            "CallMcpTool",
            Value::obj(vec![("ToolName", Value::str("legatus_dispatch"))]),
        ),
        ("HarnessMeasure", Value::obj(vec![])),
        ("harness-measure", Value::obj(vec![])),
        (
            "harness-call",
            Value::obj(vec![("tool", Value::str("legatus-dispatch"))]),
        ),
        ("legatus-dispatch", Value::obj(vec![])),
        ("LegatusDispatch", Value::obj(vec![])),
        (
            "harness_call",
            Value::obj(vec![("Tool", Value::str("legatus_dispatch"))]),
        ),
        (
            "call-mcp-tool",
            Value::obj(vec![("tool-name", Value::str("LegatusDispatch"))]),
        ),
    ];
    for (tool, args) in subagent_cases {
        let (agy_d, claude_d) = run_both_hosts(&cfg, &repo, &deps, tool, args, true);
        assert!(agy_d, "AGY allowed subagent `{tool}`");
        assert!(claude_d, "Claude allowed subagent `{tool}`");
    }

    // Depth-4 wrapper nesting (`call_mcp_tool` x3 -> `harness_call` -> `legatus_dispatch`)
    // MUST fail closed on BOTH AGY & Claude (for subagent AND lead).
    let d4 = Value::obj(vec![
        ("ToolName", Value::str("call_mcp_tool")),
        (
            "Arguments",
            Value::obj(vec![
                ("ToolName", Value::str("call_mcp_tool")),
                (
                    "Arguments",
                    Value::obj(vec![
                        ("ToolName", Value::str("harness_call")),
                        (
                            "Arguments",
                            Value::obj(vec![("tool", Value::str("legatus_dispatch"))]),
                        ),
                    ]),
                ),
            ]),
        ),
    ]);
    for sub in [true, false] {
        let (agy_d, claude_d) =
            run_both_hosts(&cfg, &repo, &deps, "call_mcp_tool", d4.clone(), sub);
        assert!(agy_d, "AGY allowed depth-4 wrapper (subagent={sub})");
        assert!(claude_d, "Claude allowed depth-4 wrapper (subagent={sub})");
    }

    // Sanity: depth-3 wrapper targeting a benign read-only tool remains allowed.
    let d3_ok = Value::obj(vec![
        ("ToolName", Value::str("call_mcp_tool")),
        (
            "Arguments",
            Value::obj(vec![
                ("ToolName", Value::str("harness_call")),
                (
                    "Arguments",
                    Value::obj(vec![("tool", Value::str("stele_search"))]),
                ),
            ]),
        ),
    ]);
    let (agy_d, claude_d) = run_both_hosts(&cfg, &repo, &deps, "call_mcp_tool", d3_ok, true);
    assert!(!agy_d, "AGY falsely denied depth-3 benign tool");
    assert!(!claude_d, "Claude falsely denied depth-3 benign tool");

    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn mr2_l3_blocks_kebab_tool_names_and_kebab_param_keys_on_both_hosts() {
    let repo = tmp_repo("l3");
    let cfg = Config::builtin();
    let deps = make_deps(&repo);

    let file_cases: Vec<(&str, Value)> = vec![
        (
            "write-file",
            Value::obj(vec![(
                "file_path",
                Value::str(".sigillum/spec-lock.manifest"),
            )]),
        ),
        (
            "edit-file",
            Value::obj(vec![(
                "file_path",
                Value::str(".sigillum/spec-lock.manifest"),
            )]),
        ),
        (
            "delete-file",
            Value::obj(vec![("path", Value::str(".sigillum/spec-lock.manifest"))]),
        ),
        (
            "remove-file",
            Value::obj(vec![("path", Value::str(".sigillum/spec-lock.manifest"))]),
        ),
        (
            "apply-patch",
            Value::obj(vec![(
                "patch-text",
                Value::str("*** Update File: .sigillum/spec-lock.manifest\n@@\n-a\n+b\n"),
            )]),
        ),
        (
            "write_file",
            Value::obj(vec![(
                "file-path",
                Value::str(".sigillum/spec-lock.manifest"),
            )]),
        ),
        (
            "Write",
            Value::obj(vec![("file-path", Value::str("specs/auth.spec.md"))]),
        ),
        (
            "multi-edit",
            Value::obj(vec![(
                "edits",
                Value::Array(vec![Value::obj(vec![(
                    "file-path",
                    Value::str("specs/auth.spec.md"),
                )])]),
            )]),
        ),
        (
            "run-command",
            Value::obj(vec![(
                "command",
                Value::str("rm .sigillum/spec-lock.manifest"),
            )]),
        ),
        (
            "run_command",
            Value::obj(vec![(
                "command-line",
                Value::str("rm .sigillum/spec-lock.manifest"),
            )]),
        ),
        (
            "Bash",
            Value::obj(vec![(
                "command-line",
                Value::str("rm .sigillum/spec-lock.manifest"),
            )]),
        ),
    ];
    for (tool, args) in file_cases {
        let (agy_d, claude_d) = run_both_hosts(&cfg, &repo, &deps, tool, args, false);
        assert!(agy_d, "AGY allowed `{tool}` targeting protected file");
        assert!(claude_d, "Claude allowed `{tool}` targeting protected file");
    }

    let _ = std::fs::remove_dir_all(&repo);
}
