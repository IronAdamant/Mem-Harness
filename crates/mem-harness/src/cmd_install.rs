use crate::agy_install;
use mh_json::Value;
use std::path::{Path, PathBuf};

pub(crate) const HOOKS: &[(&str, Option<&str>, &str)] = &[
    (
        "SessionStart",
        Some("startup|resume|clear|compact"),
        "session-start",
    ),
    ("UserPromptSubmit", None, "prompt-submit"),
    ("PreToolUse", Some(mh_hooks::hub::GATE_MATCHER), "pre-tool"),
    ("PostToolUse", None, "post-tool"),
    ("SubagentStart", None, "subagent-start"),
    ("PreCompact", None, "pre-compact"),
    ("PostCompact", None, "post-compact"),
    ("Stop", None, "stop"),
    ("SubagentStop", None, "subagent-stop"),
];

/// Whether `exe` lies in a one-off package runner's cache (`npx`, `pnpm
/// dlx`, `bunx`), which the runner may clear or replace at any time. Under
/// `npm install -g` the native binary sits at a path with no version in it
/// (`.../node_modules/@iron_adamant/mem-harness-<os>-<cpu>/mem-harness`),
/// which an upgrade keeps; a cache path does not survive.
pub(crate) fn in_runner_cache(exe: &Path) -> bool {
    let parts: Vec<String> = exe
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    parts.iter().enumerate().any(|(i, p)| {
        p == "_npx"
            || p.starts_with("bunx-")
            || (p == "dlx" && parts[..i].iter().any(|q| q.contains("pnpm")))
    })
}

pub(crate) const RUNNER_CACHE_WARNING: &str = "\
warning: this mem-harness runs from a package runner's cache (npx, pnpm dlx or bunx).
The path printed below stops working when that cache is cleared or the version changes,
and every hook would then fail. Install it for good and run install again:
  npm install -g @iron_adamant/mem-harness
  mem-harness install";

pub(crate) fn claude_hooks_json(exe: &str) -> Value {
    Value::obj(vec![(
        "hooks",
        Value::obj(
            HOOKS
                .iter()
                .map(|(key, matcher, event)| {
                    let mut entry = Vec::new();
                    if let Some(m) = matcher {
                        entry.push(("matcher", Value::str(*m)));
                    }
                    entry.push((
                        "hooks",
                        Value::Array(vec![Value::obj(vec![
                            ("type", Value::str("command")),
                            ("command", Value::str(exe)),
                            (
                                "args",
                                Value::Array(vec![Value::str("hook"), Value::str(*event)]),
                            ),
                        ])]),
                    ));
                    (*key, Value::Array(vec![Value::obj(entry)]))
                })
                .collect(),
        ),
    )])
}

pub(crate) fn cmd_install(rest: &[String]) -> Result<(), String> {
    let mut host = "claude".to_string();
    let mut out_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--host" => {
                let Some(val) = rest.get(i + 1) else {
                    return Err("install: missing value for --host (use claude or agy)".into());
                };
                host = val.to_ascii_lowercase();
                i += 2;
            }
            s if s.starts_with("--host=") => {
                host = s["--host=".len()..].to_ascii_lowercase();
                i += 1;
            }
            "--out" => {
                let Some(val) = rest.get(i + 1) else {
                    return Err("install: missing value for --out".into());
                };
                out_dir = Some(PathBuf::from(val));
                i += 2;
            }
            s if s.starts_with("--out=") => {
                out_dir = Some(PathBuf::from(&s["--out=".len()..]));
                i += 1;
            }
            other => {
                return Err(format!(
                    "install: unexpected argument {other:?} (use --host claude|agy [--out DIR])"
                ));
            }
        }
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot find own path: {e}"))?;
    if in_runner_cache(&exe) {
        eprintln!("{RUNNER_CACHE_WARNING}\n");
    }
    let exe = exe.display().to_string();
    if host == "agy" {
        let dir = out_dir.unwrap_or_else(|| std::env::temp_dir().join("mem-harness-agy-plugin"));
        agy_install::write_plugin(&dir, &exe)?;
        let shown = dir.display().to_string();
        let (q_dir, q_exe) = if cfg!(windows) {
            (ps_quote(&shown), ps_quote(&exe))
        } else {
            (sh_quote(&shown), sh_quote(&exe))
        };
        println!("# Wrote AGY hooks + rules plugin to {shown}");
        println!(
            "# 1. Register the MCP server globally (so AGY launches it with first-class AGY HostProfile):"
        );
        println!("agy mcp add mem-harness {q_exe} mcp --host agy\n");
        println!("# 2. Install the hooks + rules plugin into AGY (~/.gemini/config/plugins/mem-harness):");
        println!("agy plugin validate {q_dir} --strict");
        println!("agy plugin install {q_dir}\n");
        println!("# 3. Restart AGY; the mem-harness MCP server, native hooks and rules load automatically.");
        println!("# 4. (Optional) Launch AGY inside a Legatus OS-kernel write-fence:");
        println!("legatus wrap --rw <project> --preset agy,mem-harness -- agy --no-server");
        println!(
            "#    Tip: add `--allow-git-write` to enable `git commit` and `probatio_mutate_diff` (`git worktree add`) while keeping `.git/hooks`, `.git/config`, `.git/config.worktree`, and `.sigillum` kernel-locked."
        );
        return Ok(());
    }
    if host != "claude" {
        return Err(format!(
            "install: unknown --host {host:?}; use claude or agy"
        ));
    }
    if out_dir.is_some() {
        return Err("install: --out is only used with --host agy".into());
    }
    let hooks = claude_hooks_json(&exe);
    if cfg!(windows) {
        let q = ps_quote(&exe);
        println!(
            "# 0. Back up both files first (PowerShell; Roll back in the README restores these):"
        );
        println!("$stamp = Get-Date -Format yyyyMMdd-HHmmss");
        println!(
            "Copy-Item \"$HOME\\.claude.json\" \"$HOME\\.claude.json.bak-mem-harness-$stamp\""
        );
        println!("Copy-Item \"$HOME\\.claude\\settings.json\" \"$HOME\\.claude\\settings.json.bak-mem-harness-$stamp\"\n");
        println!("# 1. Add the MCP server for every project (writes ~/.claude.json):");
        println!("claude mcp add --scope user mem-harness -- {q} mcp\n");
    } else {
        let q = sh_quote(&exe);
        println!("# 0. Back up both files first (Roll back in the README restores these):");
        println!("stamp=$(date +%Y%m%d-%H%M%S)");
        println!("cp ~/.claude.json ~/.claude.json.bak-mem-harness-$stamp");
        println!("cp ~/.claude/settings.json ~/.claude/settings.json.bak-mem-harness-$stamp\n");
        println!("# 1. Add the MCP server for every project (writes ~/.claude.json):");
        println!("claude mcp add --scope user mem-harness -- {q} mcp\n");
    }
    println!("#    and remove the per-tool servers it replaces, for example:");
    println!("#    claude mcp remove --scope user libellus   (likewise relatum, adsertio, chisel, ...)\n");
    println!("# 2. Merge this into ~/.claude/settings.json, replacing the Libellus and Adsertio hooks:\n{}\n", hooks.to_json());
    println!("# 3. Restart Claude Code; /mcp should show mem-harness connected.");
    println!("#    Old servers or hooks left in place show every tool and the brief twice.");
    Ok(())
}

/// Quote for a POSIX shell: `'...'`, with each `'` written `'\''`.
pub(crate) fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Quote for PowerShell: `'...'`, with each `'` doubled.
pub(crate) fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
