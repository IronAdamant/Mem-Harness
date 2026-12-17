//! `mem-harness gate status` and person-only `mem-harness gate waive`.

use mh_core::{inbox, project};
use mh_hooks::verdict::{self, Ctx};
use mh_json::Value;
use std::io::IsTerminal;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Environment variables set by host agent runtimes; when any is present,
/// `gate waive` refuses because a person in a terminal must issue waivers.
const AGENT_ENV_EXACT: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_PID",
    "MEM_HARNESS_AGENT_ID",
    "MEM_HARNESS_SESSION_ID",
    "AGY_SESSION_ID",
    "CODEX_SESSION_ID",
    "GROK_SESSION_ID",
];

const AGENT_ENV_PREFIXES: &[&str] = &["CLAUDE_CODE_", "ANTIGRAVITY_"];

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn os_user() -> String {
    for k in ["USERNAME", "USER", "LOGNAME"] {
        if let Ok(v) = std::env::var(k) {
            let t = v.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

/// Returns `Some(reason)` when the environment looks like an agent session
/// rather than a person at a terminal.
pub fn agent_session_refusal_in<'a, I>(vars: I, stdin_tty: bool, stdout_tty: bool) -> Option<String>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    if !stdin_tty || !stdout_tty {
        return Some(
            "gate waive requires an interactive terminal (stdin and stdout must be terminals); an agent cannot waive its own gate".into(),
        );
    }
    for (k, v) in vars {
        if v.trim().is_empty() {
            continue;
        }
        let upper = k.to_ascii_uppercase();
        if upper == "MEM_HARNESS" && v.trim() == "1" {
            return Some(
                "gate waive refused: MEM_HARNESS=1 indicates a harness-managed agent session; run this command yourself in a plain terminal".into(),
            );
        }
        if AGENT_ENV_EXACT.contains(&upper.as_str())
            || AGENT_ENV_PREFIXES.iter().any(|p| upper.starts_with(p))
        {
            return Some(format!(
                "gate waive refused: environment variable {k} indicates an agent session; run this command yourself in a plain terminal"
            ));
        }
    }
    None
}

fn check_person_terminal() -> Result<(), String> {
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    if let Some(why) = agent_session_refusal_in(
        pairs,
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    ) {
        return Err(why);
    }
    Ok(())
}

pub fn cmd_gate(rest: &[String]) -> Result<(), String> {
    match rest.first().map(String::as_str) {
        Some("status") => cmd_gate_status(&rest[1..]),
        Some("waive") => cmd_gate_waive(&rest[1..]),
        _ => Err(
            "usage: mem-harness gate status [--json] | mem-harness gate waive --worktree PATH --base REF --head REF --reason TEXT".into(),
        ),
    }
}

fn cmd_gate_status(rest: &[String]) -> Result<(), String> {
    let json = match rest {
        [] => false,
        [f] if f == "--json" => true,
        _ => return Err("gate status takes only --json".into()),
    };
    let root = project::root()?;
    let harness = inbox::harness_dir(&root);
    let ctx = Ctx {
        project: &root,
        harness: harness.as_deref(),
        run: &mh_hooks::run_command,
        now: now_secs(),
    };
    let l = verdict::listing(&ctx, true);
    if json {
        let out = Value::obj(vec![
            (
                "red",
                Value::Array(l.red.iter().map(verdict::Verdict::to_value).collect()),
            ),
            (
                "green",
                Value::Array(l.green.iter().map(verdict::Verdict::to_value).collect()),
            ),
            (
                "waivers",
                Value::Array(l.waivers.iter().map(verdict::Waiver::to_value).collect()),
            ),
            (
                "past_waivers",
                Value::Array(
                    l.past_waivers
                        .iter()
                        .map(verdict::Waiver::to_value)
                        .collect(),
                ),
            ),
        ]);
        println!("{}", out.to_json());
        return Ok(());
    }
    if l.red.is_empty() && l.waivers.is_empty() && l.green.is_empty() && l.past_waivers.is_empty() {
        println!("No standing reviewer-gate verdicts or waivers.");
        return Ok(());
    }
    if !l.red.is_empty() {
        println!("RED verdicts ({}):", l.red.len());
        for v in &l.red {
            println!(
                "  {} ({} at {}):",
                v.diff.label(),
                v.tool,
                verdict::utc(v.at)
            );
            for h in &v.hits {
                println!("    - {}", h.shown());
            }
            if v.more > 0 {
                println!("    - (+{} more)", v.more);
            }
            println!("    waive: {}", verdict::waive_command(&v.diff));
        }
    }
    if !l.waivers.is_empty() {
        println!("Standing waivers ({}):", l.waivers.len());
        for w in &l.waivers {
            println!("  - {}", w.line());
        }
    }
    if !l.green.is_empty() {
        println!("Green verdicts: {}", l.green.len());
    }
    if !l.past_waivers.is_empty() {
        println!("Past waivers (worktree moved on): {}", l.past_waivers.len());
    }
    Ok(())
}

fn cmd_gate_waive(rest: &[String]) -> Result<(), String> {
    check_person_terminal()?;
    let mut worktree: Option<String> = None;
    let mut base: Option<String> = None;
    let mut head: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let take_val = |flag: &str, idx: usize| -> Result<String, String> {
            rest.get(idx + 1)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match rest[i].as_str() {
            "--worktree" => {
                worktree = Some(take_val("--worktree", i)?);
                i += 2;
            }
            "--base" => {
                base = Some(take_val("--base", i)?);
                i += 2;
            }
            "--head" => {
                head = Some(take_val("--head", i)?);
                i += 2;
            }
            "--reason" => {
                reason = Some(take_val("--reason", i)?);
                i += 2;
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    let worktree = worktree.ok_or("missing --worktree <path>")?;
    let base = base.ok_or("missing --base <ref>")?;
    let head = head.ok_or("missing --head <ref>")?;
    let reason = reason.ok_or("missing --reason <text>")?;

    let root = project::root()?;
    let harness = inbox::harness_dir(&root);
    let ctx = Ctx {
        project: &root,
        harness: harness.as_deref(),
        run: &mh_hooks::run_command,
        now: now_secs(),
    };
    let (w, covered) = verdict::waive(
        &ctx,
        Path::new(&worktree),
        &base,
        &head,
        &reason,
        &os_user(),
    )?;
    println!("Waived: {}", w.line());
    if let Some(v) = covered {
        println!("Covered red verdict: {}", v.evidence());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_waive_refuses_non_tty_and_agent_session_env_vars() {
        assert!(agent_session_refusal_in([], false, true).is_some());
        assert!(agent_session_refusal_in([], true, false).is_some());
        assert!(agent_session_refusal_in([("CLAUDECODE", "1")], true, true).is_some());
        assert!(agent_session_refusal_in([("CLAUDE_CODE_SESSION", "s1")], true, true).is_some());
        assert!(agent_session_refusal_in([("ANTIGRAVITY_SESSION", "a1")], true, true).is_some());
        assert!(agent_session_refusal_in([("MEM_HARNESS", "1")], true, true).is_some());
        assert!(agent_session_refusal_in([("AGY_SESSION_ID", "x")], true, true).is_some());
        // Windows preserves lowercase env var names; checks must be case-insensitive.
        assert!(agent_session_refusal_in([("claudecode", "1")], true, true).is_some());
        assert!(agent_session_refusal_in([("claude_code_session_id", "x")], true, true).is_some());
        assert!(
            agent_session_refusal_in([("antigravity_conversation_id", "x")], true, true).is_some()
        );
        assert!(agent_session_refusal_in([("mem_harness", "1")], true, true).is_some());
        assert!(agent_session_refusal_in([("HOME", "/home/alice")], true, true).is_none());
    }
}
