//! Antigravity (AGY) plugin generator for `mem-harness install --host agy`.

use mh_json::Value;
use std::path::Path;

const AGY_RULES_MD: &str = "\
# Mem-Harness (AGY Integration)

You have the `mem-harness` MCP server connected, fronting 11 std-only Rust agent tools with single-owner deduplication and externalized per-project stores.

## Core Harness Commands
- **Readiness & active tools**: `harness_status` (or `harness_brief` after `/compact`).
- **Find the right tool**: `harness_ask` in plain words; use `harness_call` when a project's `listed_tools` hides a tool.
- **Role cards & templates**: `harness_template` (`builder`, `reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`).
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

## AGY Notes
- Lifecycle hooks (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) run the native `mem-harness hook --host agy` binary directly (no Node.js bridge).
- After `/compact`, call `harness_brief` to reload current rules, task board, claims, plan state, and open issues.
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
        && exe
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'+' | b'@' | b':'))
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
                Value::Array(vec![Value::obj(vec![
                    ("matcher", Value::str(edit_matcher)),
                    ("hooks", Value::Array(vec![handler(exe, "pre-tool", 10)])),
                ])]),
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
                "Native lifecycle hooks and rules fronting eleven std-only Rust agent tools.",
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
        assert!(hooks
            .get("mem-harness")
            .and_then(|h| h.get("PreInvocation"))
            .is_some());
        assert!(hooks
            .get("mem-harness")
            .and_then(|h| h.get("PreToolUse"))
            .is_some());
        assert!(hooks
            .get("mem-harness")
            .and_then(|h| h.get("PostToolUse"))
            .is_some());
        assert!(!dir.join("mcp_config.json").exists());
        assert!(dir.join("rules").join("AGENTS.md").is_file());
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
