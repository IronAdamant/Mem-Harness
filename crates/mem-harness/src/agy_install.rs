//! Antigravity (AGY) plugin generator for `mem-harness install --host agy`.

use mh_json::Value;
use std::path::Path;

const AGY_RULES_MD: &str = "\
# Mem-Harness (AGY Integration)

You have the `mem-harness` MCP server connected (`--host agy`), fronting nineteen std-only Rust agent tools (14 core + 5 optional Phase 5, sharing embedded `Velum v0.3.7`) with single-owner deduplication, lazy-spawn + disk schema caching, dynamic per-call `project_root` routing, and externalized per-project stores.

## Core Harness & Composite Facade Commands
- **Readiness & active tools**: `harness_status` returns a compact `<2 KB` 5-state health summary (`UNINDEXED | INDEXING | READY_EMPTY | READY | ERROR` + `NOT_INSTALLED`); pass `verbose: true` for full backend diagnostics, allow-lists, and `tool_ledger`.
- **5 Composite Facades** (always in your top-level menu, `<2 KB` compact default, gracefully skip uninstalled backends):
  - `harness_code_impact` (`stele` + `wikifier` + `atlas` + `limes`)
  - `harness_verify_diff` (`chisel` + `probatio` + `adsertio` + `certum` + `bilanx`, chaining chisel-impacted tests into `probatio`)
  - `harness_remember` (`relatum` + `libellus` + `mnema` + `praxis` routed by `(scope, kind)`)
  - `harness_recall` (`relatum` + `libellus` + `mnema` + `praxis` + `adsertio` hybrid deduplicated recall)
  - `harness_brief` (`<800`-token compact repo brief, or `markdown: true` for `<1,000`-token portable Markdown)
- **Find & lint**: `harness_ask` routes questions to exact schemas (honoring `do_not_use_for` / `route_to`); `harness_lint_brief` runs static anti-smuggling checks and H2 `#L<start>-L<end>` handoff index verification; `harness_call` invokes any unlisted enabled tool.
- **Role Kernels & Verification Council**: `harness_template` supports all 8 Role Kernels (`coordinator`, `scout`, `analyst`, `debugger`, `builder`, `runner`, `critic`, `steward`), 3-Lens Verification Council templates (`verify_tracer`, `verify_breaker`, `verify_simplifier`), `scout_brief`, and additional cards (`reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`).
- **Bootstrap missing memory stores**: `harness_init` (most tools also auto-create their store on first write).

## Single-Owner Tool Map
- **Code search, definitions, references, impact**: `stele_*`
- **Import graph, wiki health, file change journal**: `wikifier_*`
- **Test impact, runner-gate, risk triage, failure issues**: `chisel_*`
- **Multi-file plans & clean-checkout verification**: `trammel_*`
- **Mutation testing & seeded faults**: `probatio_*` (`estimate: true` first)
- **Evidence-checked claims**: `adsertio_*`
- **Private notes, task board & cost ledger**: `libellus_*` (pass `agent=\"main\"` unless assigned another name)
- **Shared rules, conventions & swarm notes**: `relatum_*`
- **Live locks, messages, hand-backs, plan gates & seals**: `hub_*` (muted for native overlap under AGY unless `shared_worktree_locks: true`)
- **Canonical content hashes, spec-lock & manifests**: `sigillum_*`
- **Stuck background process watchman**: `vigil_*`
- **Cross-project bitemporal semantic memory, rooms, docs & personal skills**: `mnema_*`
- **Macro architecture knowledge graph, Leiden communities, Brandes God Nodes & cross-modal SQL/Terraform/COBOL impact**: `atlas_*`
- **External-RSI lesson lifecycle, reusable verification oracles & survivor-driven minimal test-plan**: `praxis_*`
- **Optional Phase 5 backends**: `certum_*` (formal verification & contract guard), `limes_*` (trust-boundary & TCB axiom ledger), `bilanx_*` (differential equivalence & property/fuzz oracle), `fabrica_*` (declarative offline toolchain probe, cross-OS `fabrica_preflight` CI checker, baseline manager & SecOps/SPDX auditor), and `legatus_*` (**strictly lead-only** stratified cross-model headless dispatcher & OS-native kernel write-fence / Lethal-Trifecta sandbox runner; interactive macOS/Linux/Windows sessions can be fenced via `legatus wrap --rw <project> --preset agy,mem-harness -- agy --no-server` (`probatio_mutate_diff` falls back cleanly without touching `.git`; add `--allow-git-write` only when you need `git commit` / branch writes inside the session while keeping `.git/hooks`, `.git/config`, `.git/config.worktree`, `.git/modules`, and `.sigillum` kernel-locked; blocked for sub-agents).

## AGY Notes
- Supported AGY lifecycle hooks (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) run native `mem-harness hook --host agy` directly, skipping `$HOME` across `workspacePaths[]`, pre-warming installed indexers non-blockingly, and delivering queued hints/news at `PreInvocation` (`mem-harness hook --host agy pre-compact|post-compact|subagent-start|subagent-stop` remain available via CLI for compatibility).
- `.sigillum/spec-lock.manifest` paths, ancestor directory renames/deletes, and human-only CLI unlock/defer commands are blocked in `PreToolUse`, alongside the Zero-Reuse Failed-Agent Ratchet across all three resume surfaces.
- Never place stale workspace-local hook/rule shadow copies in `.gemini/` or `.claude/` that duplicate the installed global bundle (`mem-harness doctor` flags shadow copies).
";

/// Quote a binary path for `cmd /c` (Windows) or `sh -c` (Unix) in AGY `hooks.json`.
fn hook_command(exe: &str, event: &str) -> String {
    if cfg!(windows) {
        if exe.contains([' ', '&', '(', ')', '^', ';', ',']) {
            format!("\"{exe}\" hook --host agy {event}")
        } else {
            format!("{exe} hook --host agy {event}")
        }
    } else if !exe.is_empty()
        && exe.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'+' | b'@' | b':')
        })
    {
        format!("{exe} hook --host agy {event}")
    } else {
        format!("'{}' hook --host agy {event}", exe.replace('\'', "'\\''"))
    }
}

fn handler(exe: &str, event: &str, timeout: i64) -> Value {
    Value::obj(vec![
        ("type", Value::str("command")),
        ("command", Value::str(hook_command(exe, event))),
        ("timeout", Value::Num(timeout.to_string())),
    ])
}

/// Build the AGY `hooks.json` object pointing straight at the native binary.
///
/// Emits ONLY the AGY-supported hook events (`SessionStart`, `PreInvocation`,
/// `PreToolUse`, `PostToolUse`, `Stop`) and valid AGY tool matchers (no
/// Claude-only `Task`) so `agy plugin validate <dir> --strict` exits `0` with
/// `0` warnings (`C1-E2E-7`). CLI `mem-harness hook --host agy pre-compact |
/// post-compact | subagent-start | subagent-stop` remain supported directly.
pub fn agy_hooks_json(exe: &str) -> Value {
    let edit_matcher = mh_hooks::agy::AGY_GATE_MATCHER;
    let dispatch_matcher = mh_hooks::agy::AGY_DISPATCH_MATCHER;
    let post_matcher = mh_hooks::agy::AGY_POST_TOOL_MATCHER;
    Value::obj(vec![(
        "mem-harness",
        Value::obj(vec![
            (
                "SessionStart",
                Value::Array(vec![handler(exe, "session-start", 20)]),
            ),
            (
                "PreInvocation",
                Value::Array(vec![handler(exe, "pre-invocation", 15)]),
            ),
            (
                "PreToolUse",
                Value::Array(vec![
                    Value::obj(vec![
                        ("matcher", Value::str(edit_matcher)),
                        ("hooks", Value::Array(vec![handler(exe, "pre-tool", 10)])),
                    ]),
                    Value::obj(vec![
                        ("matcher", Value::str(dispatch_matcher)),
                        ("hooks", Value::Array(vec![handler(exe, "pre-tool", 10)])),
                    ]),
                ]),
            ),
            (
                "PostToolUse",
                Value::Array(vec![Value::obj(vec![
                    ("matcher", Value::str(post_matcher)),
                    ("hooks", Value::Array(vec![handler(exe, "post-tool", 10)])),
                ])]),
            ),
            ("Stop", Value::Array(vec![handler(exe, "stop", 15)])),
        ]),
    )])
}

/// Write a ready-to-install AGY plugin directory (`plugin.json`, `hooks.json`,
/// `rules/AGENTS.md`) to `dir`. The MCP server is registered globally via
/// `agy mcp add` so AGY launches it in the active workspace instead of the
/// plugin directory.
pub fn write_plugin(dir: &Path, exe: &str) -> Result<(), String> {
    let rules_dir = dir.join("rules");
    std::fs::create_dir_all(&rules_dir)
        .map_err(|e| format!("cannot create {}: {e}", rules_dir.display()))?;

    let plugin = Value::obj(vec![
        ("name", Value::str("mem-harness")),
        ("version", Value::str(env!("CARGO_PKG_VERSION"))),
        (
            "description",
            Value::str(
                "Native lifecycle hooks and rules fronting nineteen std-only Rust agent tools.",
            ),
        ),
        (
            "author",
            Value::obj(vec![
                ("name", Value::str("IronAdamant")),
                ("url", Value::str("https://github.com/IronAdamant")),
            ]),
        ),
        (
            "repository",
            Value::str("https://github.com/IronAdamant/Mem-Harness"),
        ),
    ]);
    let hooks = agy_hooks_json(exe);

    let files = [
        (dir.join("plugin.json"), format!("{}\n", plugin.to_json())),
        (dir.join("hooks.json"), format!("{}\n", hooks.to_json())),
        (rules_dir.join("AGENTS.md"), AGY_RULES_MD.to_string()),
    ];
    for (path, content) in files {
        std::fs::write(&path, content)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_valid_agy_plugin_bundle() {
        let dir = std::env::temp_dir().join(format!("mh-agy-plugin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        write_plugin(&dir, "mem-harness").unwrap();
        let plugin =
            mh_json::parse(&std::fs::read_to_string(dir.join("plugin.json")).unwrap()).unwrap();
        assert_eq!(
            plugin.get("name").and_then(Value::as_str),
            Some("mem-harness")
        );
        let hooks =
            mh_json::parse(&std::fs::read_to_string(dir.join("hooks.json")).unwrap()).unwrap();
        let mh = hooks.get("mem-harness").unwrap();
        for ev in [
            "SessionStart",
            "PreInvocation",
            "PreToolUse",
            "PostToolUse",
            "Stop",
        ] {
            assert!(mh.get(ev).is_some(), "missing AGY lifecycle event {ev}");
        }
        // C1-E2E-7: unsupported AGY events must not be emitted in hooks.json.
        for bad_ev in ["SubagentStart", "SubagentStop", "PreCompact", "PostCompact"] {
            assert!(
                mh.get(bad_ev).is_none(),
                "AGY hooks.json must not emit unsupported event {bad_ev}"
            );
        }
        assert_eq!(
            plugin.get("version").and_then(Value::as_str),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert!(!dir.join("mcp_config.json").exists());
        assert!(dir.join("rules").join("AGENTS.md").is_file());

        // PreToolUse edit/shell entry must include run_command for shell guards,
        // and dispatch entry must cover all DISPATCH_TOOLS.
        let pre = mh.get("PreToolUse").and_then(Value::as_array).unwrap();
        let edit_matcher = pre[0].get("matcher").and_then(Value::as_str).unwrap();
        for tool in ["run_command", "run_workflow", "manage_task"] {
            assert!(
                edit_matcher.split('|').any(|t| t == tool),
                "AGY PreToolUse matcher missing {tool}: {edit_matcher}"
            );
        }
        let rules = std::fs::read_to_string(dir.join("rules").join("AGENTS.md")).unwrap();
        assert!(
            rules.contains("--allow-git-write"),
            "AGY rules/AGENTS.md must mention --allow-git-write next to legatus wrap tip"
        );
        for forbidden in [
            "legacy cards",
            "Contract 1",
            "Contract 5",
            "Two-Phase Closure",
        ] {
            assert!(
                !rules.contains(forbidden),
                "AGY rules/AGENTS.md must not contain {forbidden:?}"
            );
        }
        let dispatch_matcher = pre[1].get("matcher").and_then(Value::as_str).unwrap();
        assert!(
            !dispatch_matcher.split('|').any(|t| t == "Task"),
            "AGY PreToolUse dispatch matcher must omit Claude-only `Task`: {dispatch_matcher}"
        );
        for tool in mh_hooks::gates::DISPATCH_TOOLS
            .iter()
            .copied()
            .filter(|t| *t != "Task")
        {
            assert!(
                dispatch_matcher.split('|').any(|t| t == tool),
                "AGY PreToolUse dispatch matcher missing {tool}: {dispatch_matcher}"
            );
        }

        // PostToolUse matcher must cover MCP gate & Two-Phase Closure tools + wrappers.
        let post = mh.get("PostToolUse").and_then(Value::as_array).unwrap();
        let post_matcher = post[0].get("matcher").and_then(Value::as_str).unwrap();
        for tool in [
            "trammel_verify_step",
            "chisel_record_result",
            "chisel_diff_impact",
            "wikifier_record_changes?",
            "harness_call",
            "call_mcp_tool",
        ] {
            assert!(
                post_matcher.contains(tool),
                "AGY PostToolUse matcher missing {tool}: {post_matcher}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hook_command_quotes_shell_metacharacters() {
        assert_eq!(
            hook_command("/usr/local/bin/mem-harness", "pre-tool"),
            "/usr/local/bin/mem-harness hook --host agy pre-tool"
        );
        if !cfg!(windows) {
            assert_eq!(
                hook_command("/Users/a$b(1)/mem-harness", "stop"),
                "'/Users/a$b(1)/mem-harness' hook --host agy stop"
            );
            assert_eq!(
                hook_command("/Users/it's/mem-harness", "stop"),
                "'/Users/it'\\''s/mem-harness' hook --host agy stop"
            );
        }
    }
}
