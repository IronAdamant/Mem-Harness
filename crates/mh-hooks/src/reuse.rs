//! Zero-Reuse Failed-Agent Ratchet & Generational Recovery (Idea 1.10).
//!
//! Blocks resuming any failed/terminated sub-agent session across all three
//! resume surfaces:
//! 1. `SendMessage` / `send_message` targeting a recipient/conversation ID
//! 2. `Agent` / `Task` / `invoke_subagent` / `dispatch_subagent` with `resume`
//! 3. Shell resume commands (`agy -r`, `claude --resume`, `nemotron-run.ps1 -Resume`)
//!
//! Continuation is permitted strictly on the 4-item Succeeded-Only Allowlist:
//! 1. Same-wave succeeded Hot critic verifying closure of prior findings.
//! 2. Succeeded curator/steward advancing Stage 2 -> Stage 4.
//! 3. Same-wave read-only `scout`/forager answering follow-up coordinate queries.
//! 4. Clean `NEEDS_SCOPE_EXPANSION` writer approval (when no failure occurred).

use crate::measure::{load_runs, RunRecord};
use mh_core::Config;
use mh_json::Value;
use std::path::Path;

/// Maximum in-place surgical remediation rounds before forcing `REVERT + Gen 2` or `SPLIT`.
pub const MAX_SURGICAL_ROUNDS: u32 = 2;
/// Maximum generations per wave (`Gen 3` is hard-blocked -> `SPLIT` or `debugger`).
pub const MAX_GENERATION: u32 = 2;

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        if let Ok(Value::Str(inner)) = mh_json::parse(t) {
            return inner;
        }
    }
    t.to_string()
}

/// Returns `true` when a succeeded run qualifies under the 4-item Succeeded-Only
/// Allowlist (never permitting post-review writer resume even for minor P2 fixes).
pub fn on_succeeded_allowlist(cfg: &Config, rec: &RunRecord) -> bool {
    if !rec.resumable || rec.outcome.starts_with("failed") {
        return false;
    }
    if rec.outcome == "needs_scope_expansion" {
        return true;
    }
    if matches!(
        rec.allowlist_role.as_str(),
        "hot_critic" | "steward" | "scout" | "scope_expansion"
    ) {
        return true;
    }
    matches!(
        cfg.templates.role_for(&rec.agent_type),
        Some(
            "critic"
                | "reviewer"
                | "review"
                | "verify_tracer"
                | "verify_breaker"
                | "verify_simplifier"
                | "steward"
                | "scout"
        )
    )
}

fn find_target_run(runs: &[RunRecord], target_id: &str) -> Option<RunRecord> {
    let needle = target_id.trim();
    if needle.is_empty() {
        return None;
    }
    runs.iter()
        .rev()
        .find(|r| {
            r.agent_id == needle
                || (!r.conversation_id.is_empty() && r.conversation_id == needle)
                || r.agent_name == needle
        })
        .cloned()
}

fn check_record_resume(cfg: &Config, rec: &RunRecord, target_id: &str) -> Option<String> {
    if !rec.resumable || rec.outcome.starts_with("failed") {
        let why = if rec.resume_block_reason.is_empty() {
            "Zero-Reuse Failed-Agent Ratchet: failed sessions must be terminated and replaced by a clean Gen 2 worker with a FailureCapsule."
        } else {
            rec.resume_block_reason.as_str()
        };
        return Some(format!(
            "Resume blocked for `{target_id}` (outcome={}): {why}",
            if rec.outcome.is_empty() {
                rec.end_state.as_str()
            } else {
                rec.outcome.as_str()
            }
        ));
    }
    if !on_succeeded_allowlist(cfg, rec) {
        return Some(format!(
            "Resume blocked for `{target_id}` (role={}): Zero-Reuse Ratchet permits resuming strictly on the 4-item Succeeded-Only Allowlist (Hot critic, steward, scout, or clean NEEDS_SCOPE_EXPANSION). Dispatch a fresh zero-history worker instead.",
            rec.agent_type
        ));
    }
    None
}

fn find_nonempty_str_ci(input: &Value, keys: &[&str]) -> Option<String> {
    let obj = input.as_object()?;
    for want in keys {
        let want_norm = crate::gates::normalize_tool_name(want);
        for (k, v) in obj {
            if k.eq_ignore_ascii_case(want)
                || crate::gates::normalize_tool_name(k) == want_norm
            {
                if let Some(s) = v.as_str() {
                    let val = unquote(s);
                    if !val.is_empty() {
                        return Some(val);
                    }
                }
            }
        }
    }
    None
}

fn get_arg_ci<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let obj = input.as_object()?;
    for want in keys {
        let want_norm = crate::gates::normalize_tool_name(want);
        for (k, v) in obj {
            if (k.eq_ignore_ascii_case(want)
                || crate::gates::normalize_tool_name(k) == want_norm)
                && !matches!(v, Value::Null)
            {
                if let Some(s) = v.as_str() {
                    if unquote(s).is_empty() {
                        continue;
                    }
                }
                return Some(v);
            }
        }
    }
    None
}

/// Extract the target session/agent ID from Surface 1 (`SendMessage`/`send_message`)
/// or Surface 2 (`Agent`/`Task`/`invoke_subagent`/`dispatch_subagent`).
fn extract_resume_target(tool: &str, input: &Value) -> Option<String> {
    let low = crate::gates::normalize_tool_name(tool);
    let keys: &[&str] = if low == "sendmessage" || low == "send_message" {
        &[
            "recipient",
            "conversation_id",
            "agent_id",
            "to",
            "target",
        ]
    } else if matches!(
        low.as_str(),
        "agent" | "task" | "invoke_subagent" | "dispatch_subagent"
    ) {
        &[
            "resume",
            "resume_id",
            "conversation_id",
        ]
    } else if low == "swarm" {
        let act = find_nonempty_str_ci(input, &["action"])
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if act == "model" {
            &["name", "worker", "target", "fork", "resume", "resume_id"]
        } else if act.is_empty() || act == "add" {
            &["fork", "resume", "resume_id"]
        } else {
            return None;
        }
    } else {
        return None;
    };
    find_nonempty_str_ci(input, keys)
}

/// `PreToolUse` check for Surfaces 1 & 2 plus generational (`Gen >= 3`) and
/// surgical-round (`> 2`) stagnation caps.
pub fn check_dispatch_resume(cfg: &Config, harness: Option<&Path>, v: &Value) -> Option<String> {
    let tool = v.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let input = v.get("tool_input")?;

    let parse_u32 = |val: &Value| -> u32 {
        if let Some(n) = val
            .as_i64()
            .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        {
            return if n <= 0 {
                0
            } else {
                u32::try_from(n).unwrap_or(u32::MAX)
            };
        }
        let raw = match val {
            Value::Num(s) => s.trim(),
            Value::Str(s) => s.trim(),
            _ => "",
        };
        if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            raw.parse::<u32>().unwrap_or(u32::MAX)
        } else {
            0
        }
    };
    // Check explicit generational / surgical round caps on dispatch (case/style-insensitive for AGY PascalCase).
    let gen_n = get_arg_ci(input, &["generation"])
        .map(parse_u32)
        .unwrap_or(0);
    if gen_n > MAX_GENERATION {
        return Some(format!(
            "Generation {gen_n} blocked (max {MAX_GENERATION}): 3-Question Stagnation Breaker requires SPLIT into narrower leaf seams or read-only debugger triage instead of Gen 3."
        ));
    }
    let surg = get_arg_ci(input, &["surgical_round"])
        .map(parse_u32)
        .unwrap_or(0);
    if surg > MAX_SURGICAL_ROUNDS {
        return Some(format!(
            "Surgical remediation round {surg} exceeds cap ({MAX_SURGICAL_ROUNDS}): perform path-scoped REVERT + fresh Gen 2 with FailureCapsule or SPLIT."
        ));
    }

    let target = extract_resume_target(tool, input)?;
    let h = harness?;
    let runs = load_runs(h);
    let rec = find_target_run(&runs, &target)?;
    check_record_resume(cfg, &rec, &target)
}

/// Surface 3 (`PreToolUse` shell check): detect `agy -r <id>`, `agy --resume <id>`,
/// `claude -r <id>`, `claude --resume <id>`, or `nemotron-run.ps1 -Resume <id>`
/// and block if `<id>` is marked `resumable: false` (or not on the allowlist).
pub fn check_shell_resume(
    cfg: &Config,
    harness: Option<&Path>,
    stem: &str,
    args: &[String],
) -> Option<String> {
    let target = extract_shell_resume_id(stem, args)?;
    let h = harness?;
    let runs = load_runs(h);
    let rec = find_target_run(&runs, &target)?;
    check_record_resume(cfg, &rec, &target)
}

/// Extract a resumed conversation/session ID from CLI arguments for Surface 3
/// (`agy -r`, `claude --resume`, `nemotron-run.ps1 -Resume`, `npx agy -r`,
/// and PowerShell colon-separated `-Resume:<id>` / `-r:<id>` forms).
pub fn extract_shell_resume_id(stem: &str, args: &[String]) -> Option<String> {
    let arg_stem = |raw: &str| {
        let low = raw.trim().to_ascii_lowercase().replace('\\', "/");
        let base = low.rsplit('/').next().unwrap_or(&low);
        base.strip_suffix(".exe")
            .or_else(|| base.strip_suffix(".cmd"))
            .or_else(|| base.strip_suffix(".bat"))
            .unwrap_or(base)
            .to_string()
    };
    let is_runner = matches!(
        stem,
        "npx"
            | "pnpx"
            | "bunx"
            | "npm"
            | "pnpm"
            | "yarn"
            | "node"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "sh"
            | "bash"
            | "zsh"
            | "dash"
            | "ksh"
    );
    let invokes_agent_arg = args.iter().any(|a| {
        let s = arg_stem(a);
        matches!(
            s.as_str(),
            "agy" | "claude" | "nemotron-run" | "nemotron-run.ps1"
        ) || a.to_ascii_lowercase().contains("nemotron-run")
    });
    let is_agent_cli = matches!(stem, "agy" | "claude" | "nemotron-run" | "nemotron-run.ps1")
        || (is_runner && invokes_agent_arg)
        || args
            .iter()
            .any(|a| a.to_ascii_lowercase().contains("nemotron-run"));
    if !is_agent_cli {
        return None;
    }
    for (i, tok) in args.iter().enumerate() {
        let low = tok.to_ascii_lowercase();
        if matches!(low.as_str(), "-r" | "--resume" | "-resume") {
            if let Some(next) = args.get(i + 1) {
                let id = next.trim();
                if !id.is_empty() && !id.starts_with('-') {
                    return Some(id.to_string());
                }
            }
        }
        for prefix in [
            "--resume=",
            "-resume=",
            "-r=",
            "--resume:",
            "-resume:",
            "-r:",
        ] {
            if let Some(rest) = low.strip_prefix(prefix) {
                let orig = tok[prefix.len()..].trim();
                if !rest.trim().is_empty() && !orig.is_empty() {
                    return Some(orig.to_string());
                }
            }
        }
        // Attached short flag form: `agy -rconv_bdead` / `claude -rconv_bdead`.
        if low.starts_with("-r")
            && tok.len() > 2
            && !low.starts_with("--")
            && !low.starts_with("-resume")
        {
            let orig = tok[2..].trim();
            if !orig.is_empty() {
                return Some(orig.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::measure::record_run;
    use std::collections::BTreeMap;

    #[test]
    fn blocks_failed_and_writer_resumes_but_allows_succeeded_allowlist() {
        let dir = std::env::temp_dir().join(format!("mh-reuse-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config::builtin();

        let mk = |id: &str, ty: &str, outcome: &str, resumable: bool| RunRecord {
            session_id: "s1".into(),
            agent_id: id.into(),
            conversation_id: format!("conv_{id}"),
            agent_name: format!("{ty}-{id}"),
            agent_type: ty.into(),
            lane: "w1".into(),
            wave_id: "wave-1".into(),
            generation: 1,
            surgical_round: 0,
            outcome: outcome.into(),
            resumable,
            resume_block_reason: String::new(),
            allowlist_role: String::new(),
            started_at: 1,
            ended_at: 2,
            wall_secs: 1,
            end_state: if resumable { "handed back" } else { "stopped" }.into(),
            turns: 2,
            tokens: 100,
            backend_calls: BTreeMap::new(),
        };
        record_run(&dir, &mk("b1", "builder", "failed_critic_p0", false));
        record_run(&dir, &mk("b2", "builder", "succeeded", true));
        record_run(&dir, &mk("b3", "builder", "needs_scope_expansion", true));
        record_run(&dir, &mk("c1", "critic", "succeeded", true));

        // Surface 1: SendMessage to failed builder -> denied
        let msg_fail = mh_json::parse(
            r#"{"tool_name":"SendMessage","tool_input":{"recipient":"conv_b1","message":"try again"}}"#,
        )
        .unwrap();
        assert!(check_dispatch_resume(&cfg, Some(&dir), &msg_fail).is_some());

        // Surface 2: Agent resume of succeeded writer (not scope_expansion) -> denied
        let agent_writer = mh_json::parse(
            r#"{"tool_name":"Agent","tool_input":{"resume":"b2","prompt":"fix p2"}}"#,
        )
        .unwrap();
        assert!(check_dispatch_resume(&cfg, Some(&dir), &agent_writer).is_some());

        // Succeeded-Only Allowlist #1 (Hot critic) and #4 (clean scope expansion) -> allowed
        let msg_critic = mh_json::parse(
            r#"{"tool_name":"SendMessage","tool_input":{"recipient":"conv_c1","message":"verify round 2"}}"#,
        )
        .unwrap();
        assert!(check_dispatch_resume(&cfg, Some(&dir), &msg_critic).is_none());
        let msg_expand = mh_json::parse(
            r#"{"tool_name":"send_message","tool_input":{"conversation_id":"conv_b3","message":"approved"}}"#,
        )
        .unwrap();
        assert!(check_dispatch_resume(&cfg, Some(&dir), &msg_expand).is_none());

        // Surface 3: shell `agy -r conv_b1` and `claude --resume b1` -> denied
        assert!(
            check_shell_resume(&cfg, Some(&dir), "agy", &["-r".into(), "conv_b1".into()]).is_some()
        );
        assert!(check_shell_resume(&cfg, Some(&dir), "claude", &["--resume=b1".into()]).is_some());
        assert!(
            check_shell_resume(&cfg, Some(&dir), "agy", &["-r".into(), "conv_c1".into()]).is_none()
        );

        // Gen 3 & surgical round 3 blocked
        let gen3 = mh_json::parse(
            r#"{"tool_name":"Agent","tool_input":{"generation":3,"prompt":"try again"}}"#,
        )
        .unwrap();
        assert!(check_dispatch_resume(&cfg, Some(&dir), &gen3).is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
