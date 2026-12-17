//! Antigravity (AGY) plugin generator for `mem-harness install --host agy`.

use mh_json::Value;
use std::path::Path;

const AGY_RULES_MD: &str = "\
# Mem-Harness (AGY Integration)

You have the `mem-harness` MCP server connected, fronting 14 std-only Rust agent tools (sharing the `Velum` core) with single-owner deduplication and externalized per-project stores.

## Core Harness Commands
- **Readiness & active tools**: `harness_status` (includes the 5-state `tool_ledger` and `harness_brief` after `/compact`).
- **Find the right tool**: `harness_ask` in plain words (honors `do_not_use_for` / `route_to` negative triggers); use `harness_call` when a project's `listed_tools` hides a tool.
- **Role Kernels & templates**: `harness_template` supports all 8 Role Kernels (`coordinator`, `scout`, `analyst`, `debugger`, `builder`, `runner`, `critic`, `steward`), `scout_brief`, and templates (`reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`), composable with Relatum `<id>#<slug>` DomainPacks and Chisel `verification_contract`.
- **Bootstrap missing memory stores**: `harness_init` (most tools also auto-create their store on first write).

## Single-Owner Tool Map
- **Code search, definitions, references, impact**: `stele_*`
- **Import graph, wiki health, file change journal**: `wikifier_*`
- **Test impact, risk triage, failure issues**: `chisel_*`
- **Multi-file plans & clean-checkout verification**: `trammel_*`
- **Mutation testing & seeded faults**: `probatio_*` (`estimate: true` first)
- **Evidence-checked claims**: `adsertio_*`
- **Private notes, task board & cost ledger**: `libellus_*` (pass `agent=\"main\"` unless assigned another name)
- **Shared rules, conventions & swarm notes**: `relatum_*`
- **Live locks, messages, hand-backs, plan gates & seals**: `hub_*` (pass `agent_id=\"main\"` unless assigned another name)
- **Canonical content hashes & manifests**: `sigillum_*`
- **Stuck background process watchman**: `vigil_*`
- **Cross-project bitemporal semantic memory, rooms, docs & personal skills**: `mnema_*`
- **Macro architecture knowledge graph, Leiden communities, Brandes God Nodes & cross-modal SQL/Terraform/COBOL impact**: `atlas_*`
- **External-RSI lesson lifecycle, reusable verification oracles & survivor-driven minimal test-plan**: `praxis_*`

## AGY Notes
- Full lifecycle parity (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `Stop`) runs the native `mem-harness hook --host agy` binary directly (no Node.js bridge).
- After `/compact`, call `harness_brief` to reload current rules, task board, claims, plan state, and open issues.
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
            (
                "SubagentStart",
                Value::Array(vec![handler(exe, "subagent-start", 15)]),
            ),
            (
                "SubagentStop",
                Value::Array(vec![handler(exe, "subagent-stop", 15)]),
            ),
            (
                "PreCompact",
                Value::Array(vec![handler(exe, "pre-compact", 10)]),
            ),
            (
                "PostCompact",
                Value::Array(vec![handler(exe, "post-compact", 30)]),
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
                "Native lifecycle hooks and rules fronting fourteen std-only Rust agent tools.",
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
            "SubagentStart",
            "SubagentStop",
            "PreCompact",
            "PostCompact",
            "Stop",
        ] {
            assert!(mh.get(ev).is_some(), "missing AGY lifecycle event {ev}");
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
        assert!(
            edit_matcher.split('|').any(|t| t == "run_command"),
            "AGY PreToolUse matcher missing run_command: {edit_matcher}"
        );
        let rules = std::fs::read_to_string(dir.join("rules").join("AGENTS.md")).unwrap();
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
        for tool in mh_hooks::gates::DISPATCH_TOOLS {
            assert!(
                dispatch_matcher.split('|').any(|t| t == *tool),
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
