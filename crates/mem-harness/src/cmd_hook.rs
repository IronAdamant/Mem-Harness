use crate::{child_env, load, prepare};
use mh_core::{identity, project, Config};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

fn parse_hook_args(rest: &[String]) -> Result<(String, String), String> {
    let mut host = "auto".to_string();
    let mut event: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--host" => {
                let Some(val) = rest.get(i + 1) else {
                    return Err("missing value for --host (use auto, claude or agy)".into());
                };
                host = val.to_ascii_lowercase();
                i += 2;
            }
            s if s.starts_with("--host=") => {
                host = s["--host=".len()..].to_ascii_lowercase();
                i += 1;
            }
            arg => {
                if event.is_some() {
                    return Err(format!("unexpected argument {arg:?}"));
                }
                event = Some(arg.to_string());
                i += 1;
            }
        }
    }
    if !matches!(host.as_str(), "auto" | "claude" | "agy") {
        return Err(format!("unknown --host {host:?}; use auto, claude or agy"));
    }
    let Some(ev) = event else {
        return Err(format!("give an event: {}", mh_hooks::hook::EVENTS));
    };
    Ok((host, ev))
}

/// Fallback JSON for AGY when an unexpected error or panic occurs.
/// `pre-tool` MUST fail closed (`deny`, `C1-CB-1`) — never allow on error.
fn agy_fallback(event: &str) -> &'static str {
    match event {
        "pre-tool" => {
            r#"{"decision":"deny","reason":"Mem-Harness PreToolUse hook failed closed after internal error."}"#
        }
        "stop" | "subagent-stop" => r#"{"decision":"allow"}"#,
        _ => "{}",
    }
}

fn claude_pre_tool_fail_closed(reason: &str) -> String {
    mh_json::Value::obj(vec![(
        "hookSpecificOutput",
        mh_json::Value::obj(vec![
            ("hookEventName", mh_json::Value::str("PreToolUse")),
            ("permissionDecision", mh_json::Value::str("deny")),
            ("permissionDecisionReason", mh_json::Value::str(reason)),
        ]),
    )])
    .to_json()
}

fn agy_pre_tool_fail_closed(reason: &str) -> String {
    mh_json::Value::obj(vec![
        ("decision", mh_json::Value::str("deny")),
        ("reason", mh_json::Value::str(reason)),
    ])
    .to_json()
}

/// Non-PreToolUse hooks never stop the session (`exit 0`); `pre-tool` fails
/// closed (`deny` on AGY, `deny` + non-zero exit on Claude) whenever stdin is
/// unparseable, truncated (`>1 MiB`), over-depth (`>256`), or errors (`C1-CB-1`).
pub(crate) fn cmd_hook(rest: &[String]) -> ExitCode {
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: mem-harness hook [--host auto|claude|agy] <event>\n\n\
             Events: {} (and pre-invocation for AGY)\n\
             Reads the host hook JSON payload from stdin and writes hook JSON to stdout.",
            mh_hooks::hook::EVENTS
        );
        return ExitCode::SUCCESS;
    }
    // Windows: what a hook command leaves running must not hold the host's
    // pipes to us (see mh_hooks::run).
    mh_sys::stop_std_inheritance();
    let (host, event) = match parse_hook_args(rest) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("mem-harness hook: {e}");
            return ExitCode::SUCCESS;
        }
    };
    const MAX_STDIN_BYTES: usize = 1 << 20;
    let mut raw = Vec::new();
    let _ = std::io::stdin()
        .take((MAX_STDIN_BYTES + 1) as u64)
        .read_to_end(&mut raw);
    let truncated = raw.len() > MAX_STDIN_BYTES;
    // C2-RT-9: detect AGY payload signatures in the buffered prefix BEFORE
    // rejecting truncated (`>1 MiB`) or invalid-UTF-8 payloads so `--host auto`
    // emits AGY `{"decision":"deny"}` + exit `0` instead of Claude exit `2`.
    let agy_from_bytes = mh_hooks::agy::has_agy_signature_bytes(&raw);
    let utf8_res = if truncated {
        Err(
            "PreToolUse stdin payload exceeded 1 MiB limit and was truncated (fail-closed)"
                .to_string(),
        )
    } else {
        String::from_utf8(raw)
            .map_err(|e| format!("PreToolUse stdin payload is not valid UTF-8 (fail-closed): {e}"))
    };
    let stdin = match utf8_res {
        Ok(s) => s,
        Err(reason) if event == "pre-tool" => {
            let is_agy = host == "agy" || (host == "auto" && agy_from_bytes);
            let out = if is_agy {
                agy_pre_tool_fail_closed(&reason)
            } else {
                claude_pre_tool_fail_closed(&reason)
            };
            let mut so = std::io::stdout();
            let _ = so.write_all(out.as_bytes());
            let _ = so.write_all(b"\n");
            return if is_agy {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            };
        }
        Err(_) => String::new(),
    };
    let is_agy = host == "agy"
        || (host == "auto" && (event == "pre-invocation" || mh_hooks::agy::is_agy_payload(&stdin)));
    // C1-CB-1 & C2-CB-4: PreToolUse NEVER fails open on unparseable, truncated,
    // over-depth (>256), or malformed/swapped-type JSON stdin (AGY -> explicit
    // deny + exit 0; Claude -> deny + exit 2).
    if event == "pre-tool" && !mh_hooks::hub::is_valid_pre_tool_json_for(&stdin, is_agy) {
        let reason = "PreToolUse hook refused unparseable, truncated, malformed-type, non-object, or over-depth JSON payload (fail-closed).";
        let out = if is_agy {
            agy_pre_tool_fail_closed(reason)
        } else {
            claude_pre_tool_fail_closed(reason)
        };
        let mut so = std::io::stdout();
        let _ = so.write_all(out.as_bytes());
        let _ = so.write_all(b"\n");
        return if is_agy {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(2)
        };
    }
    // A hook never stops the session, even if something panics.
    let ran = std::panic::catch_unwind(|| {
        let root_res = if is_agy {
            match mh_hooks::agy::project_root_from_stdin(&stdin) {
                Some(dir) => project::root_from(&dir),
                None => {
                    // Bug 1: if AGY supplied cwd/workspacePaths that were ALL
                    // `$HOME` or filesystem roots, never fall back to process CWD
                    // (`$HOME`); return an explicit refusal handled cleanly below.
                    let has_paths = mh_json::parse(stdin.trim()).ok().is_some_and(|v| {
                        v.get("cwd").is_some() || v.get("workspacePaths").is_some()
                    });
                    if has_paths {
                        Err("all AGY cwd/workspacePaths were $HOME or filesystem roots; skipping hook without indexing $HOME".into())
                    } else {
                        project::root()
                    }
                }
            }
        } else {
            project::root()
        };
        match root_res {
            Ok(root) => Config::load(&root).and_then(|cfg| {
                // PostToolUse runs after tool calls and starts no command:
                // it skips the environment and the project's bookkeeping.
                // PreToolUse (the write gate) runs before every edit and starts
                // one command: it gets the environment, no file work.
                match event.as_str() {
                    "post-tool" if !is_agy => {}
                    "post-tool" | "pre-tool" => child_env(&root, &cfg),
                    _ => prepare(&root, &cfg),
                }
                if is_agy {
                    mh_hooks::agy::run_agy_hook(&cfg, &root, &event, &stdin)
                } else {
                    mh_hooks::run_hook(&cfg, &root, &event, &stdin)
                }
            }),
            Err(_) if event == "pre-tool" => {
                // MH2-1: NEVER fail open on PreToolUse when CWD/workspacePaths is
                // `$HOME` or a filesystem root! Evaluate built-in guards (`gate waive`,
                // `sigillum`, `adsertio defer`, `~/.config/sigillum/`, `_harness/gate/`,
                // subagent `measure`/`legatus_*`, and cross-repo `file_root()` protections)
                // with user/builtin config and a neutral non-existent placeholder root
                // (never indexing `$HOME` or creating `_harness/`).
                let neutral_root = std::env::temp_dir().join("mem-harness-neutral-root");
                let mut cfg = Config::load(&neutral_root).unwrap_or_else(|_| Config::builtin());
                // Do not spawn CoordinationHub against a neutral placeholder or `$HOME`.
                cfg.backends.retain(|b| b.name != "hub");
                if is_agy {
                    mh_hooks::agy::run_agy_hook_with_harness(
                        &cfg,
                        &neutral_root,
                        None,
                        &event,
                        &stdin,
                    )
                } else {
                    mh_hooks::hook::run_hook_with_harness(
                        &cfg,
                        &neutral_root,
                        None,
                        &event,
                        &stdin,
                    )
                }
            }
            Err(e) => Err(e),
        }
    })
    .unwrap_or_else(|_| Err("internal error (panic); please report it".to_string()));
    match ran {
        Ok(out) => {
            let mut so = std::io::stdout();
            let _ = so.write_all(out.as_bytes());
            if !out.ends_with('\n') {
                let _ = so.write_all(b"\n");
            }
        }
        Err(e) => {
            eprintln!("mem-harness hook {event}: {e}");
            if is_agy {
                let fallback = agy_fallback(&event);
                let mut so = std::io::stdout();
                let _ = so.write_all(fallback.as_bytes());
                let _ = so.write_all(b"\n");
            } else if event == "pre-tool" {
                let out = claude_pre_tool_fail_closed(&format!(
                    "Mem-Harness PreToolUse hook failed closed after internal error: {e}"
                ));
                let mut so = std::io::stdout();
                let _ = so.write_all(out.as_bytes());
                let _ = so.write_all(b"\n");
                return ExitCode::from(2);
            }
        }
    }
    ExitCode::SUCCESS
}

pub(crate) fn cmd_brief(rest: &[String]) -> Result<(), String> {
    let mut agent_arg: Option<String> = None;
    let mut repo_arg: Option<PathBuf> = None;
    let mut markdown = false;
    let mut allow_home = project::allow_home_root_env();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--agent" => {
                let Some(name) = rest.get(i + 1) else {
                    return Err("brief: missing value for --agent".into());
                };
                agent_arg = Some(name.clone());
                i += 2;
            }
            s if s.starts_with("--agent=") => {
                agent_arg = Some(s["--agent=".len()..].to_string());
                i += 1;
            }
            "--repo" | "--project-root" => {
                let Some(p) = rest.get(i + 1) else {
                    return Err(format!("brief: missing value for {}", rest[i]));
                };
                repo_arg = Some(PathBuf::from(p));
                i += 2;
            }
            s if s.starts_with("--repo=") => {
                repo_arg = Some(PathBuf::from(&s["--repo=".len()..]));
                i += 1;
            }
            s if s.starts_with("--project-root=") => {
                repo_arg = Some(PathBuf::from(&s["--project-root=".len()..]));
                i += 1;
            }
            "--markdown" => {
                markdown = true;
                i += 1;
            }
            "--allow-home-root" => {
                allow_home = true;
                i += 1;
            }
            other => {
                return Err(format!(
                    "brief: unexpected argument {other:?}; use [--repo PATH] [--markdown] [--allow-home-root] [--agent NAME]"
                ));
            }
        }
    }
    let root = match repo_arg {
        Some(p) => project::validate_project_root(&p, allow_home)?,
        None => project::root_from_with_override(
            &std::env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?,
            allow_home,
        )?,
    };
    let cfg = Config::load(&root)?;
    prepare(&root, &cfg);
    let agent = agent_arg.unwrap_or_else(|| cfg.main_agent.clone());
    if !identity::valid_agent(&agent) {
        return Err(format!(
            "invalid agent {agent:?}: lowercase letters, digits and '-'"
        ));
    }
    if markdown {
        println!(
            "{}",
            mh_hooks::portable_brief::build_portable_markdown_brief(
                &cfg,
                &root,
                &agent,
                &mh_hooks::run_command,
            )
        );
    } else {
        println!("{}", mh_hooks::compose_brief(&cfg, &root, &agent));
    }
    Ok(())
}

pub(crate) fn cmd_ownership() -> Result<(), String> {
    let (_, cfg) = load()?;
    println!("config: {}\n\nFeature owners:", cfg.source);
    for o in &cfg.ownership {
        println!("  {:<22} {:<9} {}", o.feature, o.owner, o.why);
    }
    println!("\nHidden per backend (computed):");
    for b in &cfg.backends {
        let hidden = cfg.disabled_in(&b.name);
        let how = if b.disable_env.is_empty() {
            "-".to_string()
        } else {
            b.disable_env.clone()
        };
        println!(
            "  {:<9} {:<25} {}",
            b.name,
            how,
            if hidden.is_empty() {
                "(nothing)".into()
            } else {
                hidden.join(",")
            }
        );
        if !b.hide_tools.is_empty() {
            println!(
                "  {:<9} {:<25} {}",
                "",
                "proxy hides",
                b.hide_tools.join(",")
            );
        }
        if !b.only_tools.is_empty() {
            println!(
                "  {:<9} {:<25} {}",
                "",
                "proxy shows only",
                b.only_tools.join(",")
            );
        }
    }
    if !cfg.routes.is_empty() {
        println!("\nRoutes:");
        for r in &cfg.routes {
            println!("  {:<48} -> {}", r.question, r.tool);
        }
    }
    Ok(())
}
