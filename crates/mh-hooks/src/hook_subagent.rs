//! Subagent lifecycle hook handlers (`subagent-start` and `subagent-stop`)
//! extracted from [`crate::hook`] (`MH2-5`).
//!
//! Shared-MCP isolation audit (`C1-RT-10`):
//! - When a host runs sub-agents in isolated processes (`LEGATUS_SUBAGENT=1` or
//!   `MEM_HARNESS_SUBAGENT=1`), `mh-proxy` hides `legatus_*` and `harness_measure`
//!   from `tools/list` AND rejects all direct/`harness_call` invocations.
//! - When a host shares one persistent `mem-harness mcp` stdio process between
//!   the lead and sub-agents without per-call protocol auth headers, `SubagentStart`
//!   MUST NOT globally lock `legatus_*` on the shared process (doing so would break
//!   concurrent lead calls while a subagent is running). Instead, enforcement rests
//!   on three layers: (1) `PreToolUse` hook denial using the host's per-call
//!   `subagentId`/`agent_id`, (2) explicit subagent caller blocking (`caller_role` /
//!   `agent_role` / `subagent_id` in `mh-proxy`), and (3) isolated subagent env
//!   variables on spawned workers.

use super::hook_news::{
    domain_packs_of, feed_spend, host_of, model_of, praxis_start, praxis_stop, prompt_of,
    record_baseline, session_of,
};
use super::hook_scope::{
    check_subagent_scope, git_worktree_is_dirty, load_agent_writes, subagent_from,
};
use super::{identity_line, output, Deps, BRIEF_ROOM};
use crate::brief::{compose_brief_extras, Extras};
use mh_core::{identity::subagent_name, Config};
use mh_json::Value;
use std::path::Path;
use std::time::Duration;

pub(super) fn subagent_start(
    cfg: &Config,
    project: &Path,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> Result<String, String> {
    let name = subagent_from(stdin)?;
    let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
    let session = session_of(&v);
    let kind = v
        .get("agent_type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let id = v.get("agent_id").and_then(Value::as_str).unwrap_or("");
    if let Some(stop_msg) = crate::gates::check_reviewer_start(
        cfg,
        project,
        deps.harness.as_deref(),
        &v,
        &kind,
        deps.now,
        deps.run,
    ) {
        return Ok(output("SubagentStart", &stop_msg));
    }
    record_baseline(cfg, project, stdin, true);
    if !cfg.brief.protected.is_empty() || crate::protect::spec_lock::summary(project).configured {
        let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
        if let Some((snap, files)) = crate::snapshot::take_with_files(project, timeout, deps.run) {
            let base = crate::gates::scope_baseline_file(&deps.state, session, id);
            crate::snapshot::save_scope_baseline(&base, &snap, &files);
        }
    }
    let saved = deps
        .harness
        .as_ref()
        .and_then(|h| crate::start::load_ready_aged(h, crate::start::READY_MAX_AGE));
    let f = || saved.clone().map(|(l, _)| l).unwrap_or_default();
    let extras = Extras {
        ready: saved.as_ref().map(|_| &f as &crate::brief::ReadyFn),
        ready_age: saved.as_ref().map(|(_, age)| *age),
        ..Extras::default()
    };
    if cfg.brief.save_handbacks
        || (cfg.brief.ask_handback
            && crate::hub::backend(cfg).is_some()
            && cfg.templates.role_for(&kind) == Some("builder"))
    {
        crate::quiet::started(&deps.state, session, id, deps.now);
    }
    if cfg.brief.quiet_minutes > 0 {
        crate::quiet::seen(&deps.state, session, id, &kind, deps.now);
    }
    let domain_packs = domain_packs_of(&v);
    let contract =
        crate::gates::load_verification_contract(project, deps.harness.as_deref(), Some(&v));
    let card = crate::start::role_card_composed(
        cfg,
        deps.harness.as_deref(),
        &kind,
        &domain_packs,
        contract.as_ref(),
    )
    .map(|c| format!("{c}\n\n"))
    .unwrap_or_default();
    let handoff_sec = crate::relay::active_handoff_brief_section(
        project,
        &v,
        crate::gates::is_critic_role(cfg, &kind),
    )
    .map(|s| format!("{s}\n\n"))
    .unwrap_or_default();
    let head = format!("{}\n\n{card}{handoff_sec}", identity_line(&name));
    let extras = Extras {
        max_chars: Some(BRIEF_ROOM.saturating_sub(head.chars().count())),
        ..extras
    };
    let mut text = format!(
        "{head}{}",
        compose_brief_extras(cfg, project, &name, deps.run, &extras)
    );
    let used = mh_core::text::js_len(&text);
    let room = BRIEF_ROOM.saturating_sub(used.saturating_add(2));
    if room > 0 {
        let role = cfg.templates.role_for(&kind).unwrap_or("general");
        let input = crate::praxis::StartInput {
            session,
            agent_id: id,
            role,
            files: &[],
            model_id: model_of(&v),
            host: host_of(&v),
            max_chars: room,
        };
        if let Some(sec) = praxis_start(cfg, project, &deps.state, &input, deps, praxis_run) {
            text.push_str("\n\n");
            text.push_str(&sec);
        }
    }
    let used2 = mh_core::text::js_len(&text);
    let room2 = BRIEF_ROOM.saturating_sub(used2.saturating_add(2));
    if room2 >= 120 {
        let env_run = |p: &str, a: &[&str], cwd: &Path, t: Duration, _: &[(String, String)]| {
            (deps.run)(p, a, cwd, t)
        };
        let recall_runner: &crate::ready::Runner<'_> = praxis_run.unwrap_or(&env_run);
        let intent = prompt_of(&v).unwrap_or(&kind);
        let recall = crate::recall_sync::run_recall_sync_dedup(
            cfg,
            project,
            intent,
            room2,
            None,
            Some(&text),
            recall_runner,
        );
        if let Some(sec) = recall.section {
            text.push_str("\n\n");
            text.push_str(&sec);
        }
    }
    Ok(output("SubagentStart", &text))
}

pub(super) fn subagent_stop(
    cfg: &Config,
    project: &Path,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> Result<String, String> {
    let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
    let session = session_of(&v);
    let id = v.get("agent_id").and_then(Value::as_str).unwrap_or("");
    let kind = v.get("agent_type").and_then(Value::as_str).unwrap_or("");
    let started = crate::quiet::start_of(&deps.state, session, id);
    let report = match crate::handback::at_stop(cfg, project, &deps.state, &v, deps.now, deps.run) {
        crate::handback::AtStop::Interim(tasks) => {
            crate::handback::paused(&deps.state, &v, &tasks);
            if cfg.brief.quiet_minutes > 0 {
                crate::quiet::waiting(&deps.state, session, id, kind, &tasks, deps.now);
            }
            feed_spend(cfg, project, stdin, true, deps);
            crate::measure::record_from_hook(
                cfg,
                project,
                deps.harness.as_deref(),
                &v,
                started,
                deps.now,
                "paused",
            );
            return Ok("{}".to_string());
        }
        crate::handback::AtStop::Final(r) => r,
    };
    let agent = subagent_name(kind, id);
    let failed_reason = crate::gates::failed_stop_reason(&v);
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
    let agent_had_writes = !load_agent_writes(&deps.state, session, id).is_empty();
    let git_dirty = git_worktree_is_dirty(project, &v, &deps.state, session, id, timeout, deps.run);
    let transcript_had_activity = crate::context::record_of(&v)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|raw| {
            let t = crate::memory::last_turn(&raw, &cfg.brief);
            t.edited || t.committed
        })
        .unwrap_or(false);
    if let Some(scope_err) = check_subagent_scope(cfg, project, &v, session, id, kind, deps) {
        let label = if kind.is_empty() { "subagent" } else { kind };
        crate::handback::tell_lead(
            &deps.state,
            session,
            &format!("- `{agent}` ({label}, agent id {id}): {scope_err}"),
        );
        if failed_reason.is_none() {
            return Ok(Value::obj(vec![
                ("decision", Value::str("block")),
                ("reason", Value::str(scope_err)),
            ])
            .to_json());
        }
    }
    if failed_reason.is_none() {
        if let Some(epi_err) = crate::epistemic::check_subagent_citations(
            project,
            deps.harness.as_deref(),
            &v,
            report.as_deref(),
        ) {
            return Ok(Value::obj(vec![
                ("decision", Value::str("block")),
                ("reason", Value::str(epi_err)),
            ])
            .to_json());
        }
    }
    let relay_text = report
        .as_deref()
        .or_else(|| v.get("last_assistant_message").and_then(Value::as_str))
        .unwrap_or("");
    let dirty_disk = agent_had_writes || transcript_had_activity || git_dirty;
    let relays: Vec<crate::relay::RelayBlock> = crate::relay::parse_relay_blocks(relay_text)
        .into_iter()
        .filter(|r| !dirty_disk || !matches!(r, crate::relay::RelayBlock::ScopeExpansion { .. }))
        .collect();
    if !relays.is_empty() && failed_reason.is_none() {
        for r in &relays {
            crate::handback::tell_lead(&deps.state, session, &r.lead_line(&agent));
        }
        crate::quiet::gone(&deps.state, session, id);
        feed_spend(cfg, project, stdin, true, deps);
        let role = cfg.templates.role_for(kind).unwrap_or("general");
        let stop_input = crate::praxis::StopInput {
            session,
            agent_id: id,
            agent_name: &agent,
            role,
            host: host_of(&v),
            abnormal: false,
            had_activity: dirty_disk,
        };
        praxis_stop(cfg, project, &deps.state, &stop_input, deps, praxis_run);
        crate::handback::done(&deps.state, session, id);
        let has_scope_expansion = relays
            .iter()
            .any(|r| matches!(r, crate::relay::RelayBlock::ScopeExpansion { .. }));
        let outcome = if has_scope_expansion {
            crate::measure::RunOutcome {
                end_state: "handed back",
                outcome: "needs_scope_expansion",
                resumable: true,
                resume_block_reason: "",
                allowlist_role: "scope_expansion",
            }
        } else {
            crate::measure::RunOutcome {
                end_state: "handed back",
                outcome: "needs_user_decision",
                resumable: false,
                resume_block_reason:
                    "NEEDS_USER_DECISION requires operator choice before dispatching a fresh worker",
                allowlist_role: "",
            }
        };
        crate::measure::record_from_hook_with_outcome(
            cfg,
            project,
            deps.harness.as_deref(),
            &v,
            started,
            deps.now,
            &outcome,
        );
        return Ok("{}".to_string());
    }
    crate::quiet::gone(&deps.state, session, id);
    feed_spend(cfg, project, stdin, true, deps);
    let input = match report {
        Some(r) => {
            let mut w = v.clone();
            w.set("last_assistant_message", Value::str(r));
            w.to_json()
        }
        None => stdin.to_string(),
    };
    let out = crate::memory::stop_with(cfg, project, &input, true, deps.run, None, started)?;
    let abnormal = failed_reason.is_some();
    if out == "{}" || abnormal {
        let role = cfg.templates.role_for(kind).unwrap_or("general");
        let stop_input = crate::praxis::StopInput {
            session,
            agent_id: id,
            agent_name: &agent,
            role,
            host: host_of(&v),
            abnormal,
            had_activity: transcript_had_activity || git_dirty,
        };
        praxis_stop(cfg, project, &deps.state, &stop_input, deps, praxis_run);
    }
    if out == "{}" {
        crate::handback::done(&deps.state, session, id);
    }
    if out == "{}" || abnormal {
        let outcome = crate::measure::RunOutcome {
            end_state: if abnormal { "stopped" } else { "handed back" },
            outcome: if abnormal { "failed" } else { "succeeded" },
            resumable: !abnormal,
            resume_block_reason: failed_reason.as_deref().unwrap_or(""),
            allowlist_role: "",
        };
        crate::measure::record_from_hook_with_outcome(
            cfg,
            project,
            deps.harness.as_deref(),
            &v,
            started,
            deps.now,
            &outcome,
        );
    }
    Ok(out)
}
