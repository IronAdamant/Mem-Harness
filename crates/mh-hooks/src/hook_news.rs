//! Hook session-start, post-tool, news delivery, spend feeding, and Praxis
//! orchestration helpers extracted from [`crate::hook`] (`MH2-5`).

use super::{output, Deps, BRIEF_ROOM};
use crate::brief::{compose_brief_extras, Extras};
use mh_core::{identity::subagent_name, Config};
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) fn record_baseline(cfg: &Config, project: &Path, stdin: &str, subagent: bool) {
    let opted_in = cfg.stores.iter().any(|s| crate::stores::exists(project, s));
    if cfg.brief.nudge_on_stop && opted_in {
        let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
        crate::snapshot::record(project, stdin, subagent, timeout, &crate::run_command);
    }
}

pub(super) fn real_feed(
    input: &str,
    cwd: &Path,
    timeout: Duration,
) -> Result<crate::CmdOut, String> {
    crate::run::run_command_input("libellus", &["spend", "--stdin"], cwd, timeout, input)
}

pub(super) fn inbox_lines(deps: &Deps) -> Vec<String> {
    let Some(h) = &deps.harness else {
        return Vec::new();
    };
    mh_core::inbox::take(&mh_core::inbox::dir(h))
        .iter()
        .map(|r| format!("- {}", r.line()))
        .collect()
}

pub(super) fn feed_spend(cfg: &Config, project: &Path, stdin: &str, subagent: bool, deps: &Deps) {
    if !cfg.brief.feed_spend {
        return;
    }
    let has_store = cfg
        .stores
        .iter()
        .any(|s| s.tool == "libellus" && crate::stores::exists(project, s));
    if !has_store {
        return;
    }
    let Ok(v) = mh_json::parse(stdin.trim()) else {
        return;
    };
    let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim();
    let session = field("session_id");
    let (agent_id, kind) = (field("agent_id"), field("agent_type"));
    if session.is_empty() || (subagent && agent_id.is_empty()) {
        return;
    }
    let Some(record) = crate::context::record_of(&v) else {
        return;
    };
    let (who, name) = if subagent {
        (agent_id, subagent_name(kind, agent_id))
    } else {
        ("", cfg.main_agent.clone())
    };
    let cursor = crate::spend::cursor_file(&deps.state, session, who);
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
    crate::spend::feed(&record, &cursor, &name, project, timeout, deps.feed);
}

fn jobs_text(deps: &Deps) -> Option<String> {
    let lines = inbox_lines(deps);
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "Mem-Harness: jobs that ended while nobody asked (failed first):\n{}",
        lines.join("\n")
    ))
}

pub(super) fn session_of(v: &Value) -> &str {
    v.get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
}

pub(super) fn prompt_of(v: &Value) -> Option<&str> {
    ["prompt", "lastUserInput", "user_prompt"]
        .iter()
        .find_map(|k| v.get(k).and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
}

pub(super) fn host_of(v: &Value) -> &str {
    v.get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("claude")
}

pub(super) fn model_of(v: &Value) -> Option<&str> {
    ["model_id", "modelId", "model"]
        .iter()
        .find_map(|k| v.get(k).and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
}

pub(super) fn praxis_start(
    cfg: &Config,
    project: &Path,
    state: &Path,
    input: &crate::praxis::StartInput<'_>,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> Option<String> {
    if let Some(r) = praxis_run {
        return crate::praxis::on_start_with(cfg, project, state, input, r);
    }
    let run = |p: &str, a: &[&str], cwd: &Path, t: Duration, _: &[(String, String)]| {
        (deps.run)(p, a, cwd, t)
    };
    crate::praxis::on_start_with(cfg, project, state, input, &run)
}

pub(crate) fn praxis_stop(
    cfg: &Config,
    project: &Path,
    state: &Path,
    input: &crate::praxis::StopInput<'_>,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) {
    if let Some(r) = praxis_run {
        crate::praxis::on_stop_with(cfg, project, state, input, r);
        return;
    }
    let run = |p: &str, a: &[&str], cwd: &Path, t: Duration, _: &[(String, String)]| {
        (deps.run)(p, a, cwd, t)
    };
    crate::praxis::on_stop_with(cfg, project, state, input, &run);
}

pub(super) fn domain_packs_of(v: &Value) -> Vec<String> {
    for k in ["domain_packs", "domainPacks", "playbooks"] {
        if let Some(arr) = v.get(k).and_then(Value::as_array) {
            return arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

pub(super) fn note_path(v: &Value, deps: &Deps) -> Option<PathBuf> {
    let session = session_of(v);
    (!session.is_empty())
        .then(|| crate::quiet::session_dir(&deps.state, session).join(crate::memory::NOTE_FILE))
}

pub(super) fn main_news(cfg: &Config, project: &Path, v: &Value, deps: &Deps) -> Option<String> {
    let session = session_of(v);
    let runs = |ids: &[String]| crate::background::vigil_runs(cfg, project, session, ids, deps.run);
    let quiet = crate::quiet::check(
        &deps.state,
        session,
        cfg.brief.quiet_minutes,
        deps.now,
        &runs,
    );
    let gctx = crate::verdict::Ctx {
        project,
        harness: deps.harness.as_deref(),
        run: deps.run,
        now: deps.now,
    };
    let gate_news = crate::verdict::take_news(&gctx);
    let gate_block = (!gate_news.is_empty()).then(|| gate_news.join("\n"));
    let parts: Vec<String> = jobs_text(deps)
        .into_iter()
        .chain(quiet)
        .chain(gate_block)
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

/// What the lead's sub-agents left for it, fenced in `<stored-data>` with outer
/// prompt sentinels (`<system>`, `<instructions>`, `<untrusted_source>`)
/// defanged so untrusted relay/handback text cannot inject instructions (`MH2-5`).
pub(super) fn lead_news(v: &Value, deps: &Deps) -> Option<String> {
    let lines = crate::handback::take_lead_news(&deps.state, session_of(v));
    if lines.is_empty() {
        return None;
    }
    let fenced = mh_core::text::fence_stored_data_defanged(&lines.join("\n"));
    Some(format!("Mem-Harness: from your sub-agents:\n{fenced}"))
}

pub(super) fn with_news(
    cfg: &Config,
    project: &Path,
    out: String,
    stdin: &str,
    deps: &Deps,
) -> String {
    let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
    if v.get("stop_hook_active").and_then(Value::as_bool) == Some(true) {
        return out;
    }
    let Some(jobs) = main_news(cfg, project, &v, deps) else {
        return out;
    };
    let mut o = mh_json::parse(&out).unwrap_or_else(|_| Value::obj(vec![]));
    let reason = match o.get("reason").and_then(Value::as_str) {
        Some(r) => format!("{jobs}\n\n{r}"),
        None => jobs,
    };
    o.set("decision", Value::str("block"));
    o.set("reason", Value::str(reason));
    o.to_json()
}

pub(super) fn post_tool(cfg: &Config, project: &Path, stdin: &str, deps: &Deps) -> String {
    let Ok(v) = mh_json::parse(stdin.trim()) else {
        return "{}".to_string();
    };
    let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim();
    let agent = field("agent_id");
    let mut parts = Vec::new();
    if agent.is_empty() {
        parts.extend(main_news(cfg, project, &v, deps));
        parts.extend(lead_news(&v, deps));
    } else {
        let session = field("session_id");
        if cfg.brief.quiet_minutes > 0 {
            let kind = field("agent_type");
            crate::quiet::seen(&deps.state, session, agent, kind, deps.now);
        }
        super::hook_scope::record_agent_write(cfg, project, &deps.state, session, agent, &v);
    }
    crate::gates::observe_post_tool(project, deps.harness.as_deref(), &v, deps.now, deps.run);
    crate::handback::after_tool(cfg, project, &deps.state, &v, deps.now, deps.run);
    if field("tool_name") == crate::handback::TOOL && !agent.is_empty() {
        let started = crate::quiet::start_of(&deps.state, field("session_id"), agent);
        crate::measure::record_from_hook(
            cfg,
            project,
            deps.harness.as_deref(),
            &v,
            started,
            deps.now,
            "handed back",
        );
    }
    crate::handback::after_task_stop(cfg, project, &deps.state, &v, deps.run);
    parts.extend(crate::first_edit::after_tool(
        cfg,
        &deps.state,
        deps.harness.as_deref(),
        &v,
    ));
    if cfg.brief.context_check {
        let session = field("session_id");
        if let (false, Some(rec)) = (session.is_empty(), crate::context::record_of(&v)) {
            let file = crate::context::told_file(&deps.state, session, agent);
            let before = crate::context::told(&file);
            if before < 2 {
                if let Some(u) = crate::context::latest(&rec) {
                    let t = &cfg.templates;
                    let near = crate::context::near_file(&deps.state, session, agent);
                    if crate::context::near(u.context(), t.handback_tokens, agent.is_empty())
                        && !near.exists()
                    {
                        crate::context::set_told(&near, 1);
                        parts.push(crate::context::NEAR_TEXT.to_string());
                    }
                    if let Some((level, msg, lead)) = crate::context::message(
                        u.context(),
                        t.plan_tokens,
                        t.handback_tokens,
                        before,
                        agent.is_empty(),
                    ) {
                        crate::context::set_told(&file, level);
                        parts.extend(msg);
                        if let Some(lead) = lead {
                            let kind = field("agent_type");
                            let line = format!(
                                "- `{}` ({}, agent id {agent}) {lead}",
                                subagent_name(kind, agent),
                                if kind.is_empty() { "no type" } else { kind }
                            );
                            crate::handback::tell_lead(&deps.state, session, &line);
                        }
                    }
                }
            }
        }
    }
    if parts.is_empty() {
        return "{}".to_string();
    }
    output("PostToolUse", &parts.join("\n\n"))
}

pub(super) fn session_start(
    cfg: &Config,
    project: &Path,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> String {
    let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
    let source = v.get("source").and_then(Value::as_str).unwrap_or("");
    crate::quiet::sweep(&deps.state, session_of(&v), source);
    if praxis_run.is_some() {
        let _ = crate::warm::trigger_background_warm(cfg, project, &deps.state);
    }
    let check = || {
        let list = (deps.ready)(cfg, project);
        if let Some(h) = &deps.harness {
            crate::start::save_ready(h, &list);
        }
        list
    };
    let mut news = inbox_lines(deps);
    if let Some(h) = &deps.harness {
        if let Some(s) = mh_core::usage::previous(&mh_core::usage::dir(h)) {
            news.extend(crate::start::usage_line(&s));
        }
    }
    let notes = deps
        .harness
        .as_deref()
        .map(mh_core::inbox::take_setup_notes)
        .unwrap_or_default();
    let register = || {
        notes
            .iter()
            .cloned()
            .chain(crate::hub::register_main(cfg, project, deps.run))
            .collect()
    };
    let extras = Extras {
        ready: Some(&check),
        ready_age: None,
        news,
        setup: Some(&register),
        max_chars: Some(BRIEF_ROOM),
    };
    let mut brief = compose_brief_extras(cfg, project, &cfg.main_agent, deps.run, &extras);
    let used = mh_core::text::js_len(&brief);
    let room = BRIEF_ROOM.saturating_sub(used.saturating_add(2));
    if room > 0 {
        let input = crate::praxis::StartInput {
            session: session_of(&v),
            agent_id: "",
            role: &cfg.main_agent,
            files: &[],
            model_id: model_of(&v),
            host: host_of(&v),
            max_chars: room,
        };
        if let Some(sec) = praxis_start(cfg, project, &deps.state, &input, deps, praxis_run) {
            if !brief.is_empty() {
                brief.push_str("\n\n");
            }
            brief.push_str(&sec);
        }
    }
    let used2 = mh_core::text::js_len(&brief);
    let room2 = BRIEF_ROOM.saturating_sub(used2.saturating_add(2));
    if room2 >= 120 {
        let env_run = |p: &str, a: &[&str], cwd: &Path, t: Duration, _: &[(String, String)]| {
            (deps.run)(p, a, cwd, t)
        };
        let recall_runner: &crate::ready::Runner<'_> = praxis_run.unwrap_or(&env_run);
        let intent = prompt_of(&v).unwrap_or("session start architecture invariants");
        let recall =
            crate::recall_sync::run_recall_sync(cfg, project, intent, room2, None, recall_runner);
        if let Some(sec) = recall.section {
            if !brief.is_empty() {
                brief.push_str("\n\n");
            }
            brief.push_str(&sec);
        }
    }
    brief
}
