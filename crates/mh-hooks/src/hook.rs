//! Claude Code hook events.

use crate::brief::{compose_brief_extras, Extras};
use crate::ready::Readiness;
use mh_core::{identity::subagent_name, Config};
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Claude Code's limit for one hook text field (`additionalContext`,
/// `systemMessage`): a longer one is saved to a file
/// and the model sees a path and a preview, without being asked to read
/// it (hooks reference, "JSON output").
pub const HOOK_TEXT_MAX: usize = 10_000;

/// The room the start hooks give the brief, below [`HOOK_TEXT_MAX`] with
/// space for the lines around it.
pub const BRIEF_ROOM: usize = 9_500;

/// The fields of a hook's JSON reply Claude Code caps at [`HOOK_TEXT_MAX`].
const CAPPED: &[&str] = &["additionalContext", "systemMessage"];

/// The guard on every hook reply: a capped text field longer than
/// [`HOOK_TEXT_MAX`] keeps its whole lines that fit and ends with one line
/// saying how many were left out and which calls give them. Plain text
/// (PreCompact's instructions, which the limit does not cover) is left as
/// it is.
pub fn fit_reply(reply: String) -> String {
    let over = |v: &Value| {
        v.as_str()
            .is_some_and(|t| mh_core::text::js_len(t) > HOOK_TEXT_MAX)
    };
    let Ok(mut v) = mh_json::parse(&reply) else {
        return reply;
    };
    let fit = |t: &str| {
        mh_core::text::whole_lines(t, HOOK_TEXT_MAX, &|n| {
            format!(
                "- ({n} more lines left out: Claude Code shows a hook at most {} characters; harness_brief gives the brief, harness_status the rest.)",
                mh_core::config::group_digits(HOOK_TEXT_MAX as u64)
            )
        })
    };
    let mut changed = false;
    for key in CAPPED {
        if let Some(t) = v.get(key).filter(|x| over(x)).and_then(Value::as_str) {
            let t = fit(t);
            v.set(key, Value::str(t));
            changed = true;
        }
    }
    if let Some(h) = v.get("hookSpecificOutput").cloned() {
        let mut h = h;
        for key in CAPPED {
            if let Some(t) = h.get(key).filter(|x| over(x)).and_then(Value::as_str) {
                let t = fit(t);
                h.set(key, Value::str(t));
                changed = true;
            }
        }
        if changed {
            v.set("hookSpecificOutput", h);
        }
    }
    if changed {
        v.to_json()
    } else {
        reply
    }
}

fn output(event: &str, text: &str) -> String {
    Value::obj(vec![(
        "hookSpecificOutput",
        Value::obj(vec![
            ("hookEventName", Value::str(event)),
            ("additionalContext", Value::str(text)),
        ]),
    )])
    .to_json()
}

/// The line that tells a sub-agent its name.
pub fn identity_line(name: &str) -> String {
    format!(
        "You are agent `{name}`. Pass agent=\"{name}\" to every libellus_* call and agent_id=\"{name}\" to every hub_* call, unless your prompt names another agent."
    )
}

fn subagent_from(stdin: &str) -> Result<String, String> {
    let v = mh_json::parse(stdin.trim())
        .map_err(|e| format!("subagent-start stdin is not JSON ({})", e.msg))?;
    if v.as_object().is_none() {
        return Err(
            "subagent-start stdin must be a JSON object with agent_type and/or agent_id"
                .to_string(),
        );
    }
    let field = |k: &str| match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => match x.as_str() {
            Some(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            None => Err(format!("{k} must be a string")),
        },
    };
    let (kind, id) = (field("agent_type")?, field("agent_id")?);
    if kind.is_none() && id.is_none() {
        return Err("subagent-start stdin needs agent_type and/or agent_id".to_string());
    }
    Ok(subagent_name(
        kind.as_deref().unwrap_or(""),
        id.as_deref().unwrap_or(""),
    ))
}

/// The events `mem-harness hook` handles.
pub const EVENTS: &str = "session-start, prompt-submit, pre-tool, post-tool, subagent-start, pre-compact, post-compact, stop or subagent-stop";

/// The baseline snapshot for the stop check (see [`crate::snapshot`]),
/// when the stop check is on and would run (a store exists).
fn record_baseline(cfg: &Config, project: &Path, stdin: &str, subagent: bool) {
    let opted_in = cfg.stores.iter().any(|s| crate::stores::exists(project, s));
    if cfg.brief.nudge_on_stop && opted_in {
        let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
        crate::snapshot::record(project, stdin, subagent, timeout, &crate::run_command);
    }
}

/// What a hook reaches outside itself; tests give their own.
pub struct Deps<'a> {
    /// Commands for brief sections and git.
    pub run: &'a crate::brief::Runner<'a>,
    /// The readiness check (contract C1).
    pub ready: &'a (dyn Fn(&Config, &Path) -> Vec<Readiness> + Sync + 'a),
    /// The harness's own folder for the project (inbox, usage, saved
    /// readiness); `None` without a home folder.
    pub harness: Option<PathBuf>,
    /// Where per-agent hook state lives (context thresholds told, spend
    /// cursors): `<temp>/mem-harness`.
    pub state: PathBuf,
    /// Runs `libellus spend --stdin` with the given lines.
    pub feed: &'a crate::spend::Feed<'a>,
    /// The time now, Unix seconds (the quiet-agent watch).
    pub now: u64,
}

fn real_feed(input: &str, cwd: &Path, timeout: Duration) -> Result<crate::CmdOut, String> {
    crate::run::run_command_input("libellus", &["spend", "--stdin"], cwd, timeout, input)
}

/// Finished jobs from the inbox, failed first, each once.
fn inbox_lines(deps: &Deps) -> Vec<String> {
    let Some(h) = &deps.harness else {
        return Vec::new();
    };
    mh_core::inbox::take(&mh_core::inbox::dir(h))
        .iter()
        .map(|r| format!("- {}", r.line()))
        .collect()
}

/// Stop and SubagentStop: feed the agent's new requests to Libellus, only
/// where the project's Libellus store already exists (contract C10).
fn feed_spend(cfg: &Config, project: &Path, stdin: &str, subagent: bool, deps: &Deps) {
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

/// Jobs that ended, as one block for the main agent; `None` when none.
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

fn session_of(v: &Value) -> &str {
    v.get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
}

fn prompt_of(v: &Value) -> Option<&str> {
    ["prompt", "lastUserInput", "user_prompt"]
        .iter()
        .find_map(|k| v.get(k).and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
}

fn host_of(v: &Value) -> &str {
    v.get("host")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("claude")
}

fn model_of(v: &Value) -> Option<&str> {
    ["model_id", "modelId", "model"]
        .iter()
        .find_map(|k| v.get(k).and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
}

fn praxis_start(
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

fn domain_packs_of(v: &Value) -> Vec<String> {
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

/// Record one file written by a subagent's own PostToolUse edit tool call.
fn record_agent_write(
    cfg: &Config,
    project: &Path,
    state: &Path,
    session: &str,
    agent: &str,
    v: &Value,
) {
    if session.is_empty() || agent.is_empty() {
        return;
    }
    let tool = v.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let is_edit =
        crate::hub::GATE_TOOLS.contains(&tool) || cfg.brief.edit_tools.iter().any(|t| t == tool);
    if !is_edit {
        return;
    }
    let input = v.get("tool_input");
    let path = ["file_path", "notebook_path", "path"]
        .iter()
        .find_map(|k| input.and_then(|i| i.get(k)).and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("");
    if path.is_empty() {
        return;
    }
    let cwd = v.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
    let (_, resolved) = mh_core::project::file_root(Path::new(path), Path::new(cwd), project);
    let rel = mh_core::config::normalize_match_path(&crate::memory::relative_path(
        project,
        &resolved.to_string_lossy(),
    ));
    if rel.is_empty() {
        return;
    }
    let file = crate::gates::agent_writes_file(state, session, agent);
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::io::Write;
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| writeln!(f, "{rel}"));
}

fn load_agent_writes(
    state: &Path,
    session: &str,
    agent: &str,
) -> std::collections::BTreeSet<String> {
    let file = crate::gates::agent_writes_file(state, session, agent);
    std::fs::read_to_string(&file)
        .unwrap_or_default()
        .lines()
        .map(|l| mh_core::config::normalize_match_path(l.trim()))
        .filter(|l| !l.is_empty())
        .collect()
}

/// Code review finding 1: SubagentStop scope check blames this agent ONLY for
/// protected files that THIS agent's own PostToolUse tool calls wrote against
/// the start baseline; with no baseline it does not block; `stop_hook_active`
/// releases after blocking once; someone else's edits to protected files are
/// reported to the lead, never charged to this agent.
fn check_subagent_scope(
    cfg: &Config,
    project: &Path,
    v: &Value,
    session: &str,
    id: &str,
    kind: &str,
    deps: &Deps,
) -> Option<String> {
    if cfg.brief.protected.is_empty() {
        return None;
    }
    let agent_name = subagent_name(kind, id);
    let base_file = crate::gates::scope_baseline_file(&deps.state, session, id);
    let writes_file = crate::gates::agent_writes_file(&deps.state, session, id);
    // Block once, then release cleanly on retry (`stop_hook_active`).
    if v.get("stop_hook_active").and_then(Value::as_bool) == Some(true) {
        let _ = std::fs::remove_file(&base_file);
        let _ = std::fs::remove_file(&writes_file);
        return None;
    }
    // With no baseline taken at SubagentStart, never block on already-dirty files.
    let (b_snap, b_files) = crate::snapshot::load_scope_baseline(&base_file)?;
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
    let mut tree_mutated: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Some((now_snap, now_files)) =
        crate::snapshot::take_with_files(project, timeout, deps.run)
    {
        for p in crate::snapshot::mutated_paths(
            Some(&b_snap),
            Some(&b_files),
            &now_snap,
            &now_files,
            project,
            timeout,
            deps.run,
        ) {
            tree_mutated.insert(mh_core::config::normalize_match_path(&p));
        }
    }
    let own_writes = load_agent_writes(&deps.state, session, id);
    let mut own_protected = Vec::new();
    let mut others_protected = Vec::new();
    for p in &tree_mutated {
        if let Some((pat, rel)) = crate::protect::matched_pattern(cfg, project, Path::new(p)) {
            let entry = format!("{rel} (matches brief.protected `{pat}`)");
            if own_writes.contains(&rel) || own_writes.contains(p) {
                own_protected.push(entry);
            } else {
                others_protected.push(entry);
            }
        }
    }
    // Also check any protected file in own_writes even if git status missed it.
    for p in &own_writes {
        if let Some((pat, rel)) = crate::protect::matched_pattern(cfg, project, Path::new(p)) {
            let entry = format!("{rel} (matches brief.protected `{pat}`)");
            if !own_protected.contains(&entry) {
                own_protected.push(entry);
            }
        }
    }
    if !others_protected.is_empty() {
        let label = if kind.is_empty() { "subagent" } else { kind };
        crate::handback::tell_lead(
            &deps.state,
            session,
            &format!(
                "- Protected file(s) changed while `{agent_name}` ({label}, agent id {id}) ran (not written by its own tool calls): {}",
                others_protected.join(", ")
            ),
        );
    }
    if own_protected.is_empty() {
        let _ = std::fs::remove_file(&base_file);
        let _ = std::fs::remove_file(&writes_file);
        return None;
    }
    Some(format!(
        "Mem-Harness (SubagentStop protected-file check): your tool calls modified brief.protected file(s): {}. Revert unauthorized changes or report this to the lead.",
        own_protected.join(", ")
    ))
}

/// Where the main agent's stop leaves its note for the next prompt: the
/// session's state folder. `None` without a session id.
fn note_path(v: &Value, deps: &Deps) -> Option<PathBuf> {
    let session = session_of(v);
    (!session.is_empty())
        .then(|| crate::quiet::session_dir(&deps.state, session).join(crate::memory::NOTE_FILE))
}

/// What the main agent hears unasked: jobs that ended, then sub-agents of
/// its session that have gone quiet (checked at most every few minutes).
fn main_news(cfg: &Config, project: &Path, v: &Value, deps: &Deps) -> Option<String> {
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

/// What the lead's sub-agents left for it: hand-backs saved, and which
/// passed their plan or hand-back line. Said at its tool call or prompt,
/// never by holding its Stop (a held stop costs a request; this waits).
fn lead_news(v: &Value, deps: &Deps) -> Option<String> {
    let lines = crate::handback::take_lead_news(&deps.state, session_of(v));
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "Mem-Harness: from your sub-agents:\n{}",
        lines.join("\n")
    ))
}

/// The main agent's Stop: jobs that ended and quiet sub-agents keep it
/// going once to hear them (the owner's rule: news reaches the agent
/// unasked), added to the save nudge when there is one. Each piece of news
/// is taken or marked told as it is said, so it blocks one stop only.
fn with_news(cfg: &Config, project: &Path, out: String, stdin: &str, deps: &Deps) -> String {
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

/// PostToolUse, after every tool call of every agent: a sub-agent's call
/// is its heartbeat for the quiet watch; the main agent hears of ended jobs
/// and quiet sub-agents; any agent is told once when its context passes the
/// plan and hand-back figures, and once after its first edit. Prints `{}`
/// when it has nothing to say, and never fails. It reads only the end of
/// the agent's record.
fn post_tool(cfg: &Config, project: &Path, stdin: &str, deps: &Deps) -> String {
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
        record_agent_write(cfg, project, &deps.state, session, agent, &v);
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

/// Handle one hook event and return the one-line JSON for Claude Code's
/// stdout (no trailing newline).
pub fn run_hook(cfg: &Config, project: &Path, event: &str, stdin: &str) -> Result<String, String> {
    let ready = |c: &Config, p: &Path| crate::ready::check(c, p);
    let deps = Deps {
        run: &crate::run_command,
        ready: &ready,
        harness: mh_core::inbox::harness_dir(project),
        state: std::env::temp_dir().join("mem-harness"),
        feed: &real_feed,
        now: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    run_hook_with_praxis(
        cfg,
        project,
        event,
        stdin,
        &deps,
        Some(&crate::run::run_command_env),
    )
}

/// The session-start brief: a fresh readiness check (saved for the briefs
/// that do not run one), jobs that ended since, last session's calls.
fn session_start(
    cfg: &Config,
    project: &Path,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> String {
    let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
    let source = v.get("source").and_then(Value::as_str).unwrap_or("");
    crate::quiet::sweep(&deps.state, session_of(&v), source);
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
    // `main` registers with the hub as a root agent (it may set the plan),
    // beside the brief's sections so the start is no slower.
    // Notes the harness kept for this brief (a linked worktree's first
    // write of the shared git exclude file), then `main` registers.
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
    brief
}

/// [`run_hook`] with its outside reach given. Every reply passes
/// [`fit_reply`]: no text field goes past Claude Code's limit.
pub fn run_hook_with(
    cfg: &Config,
    project: &Path,
    event: &str,
    stdin: &str,
    deps: &Deps,
) -> Result<String, String> {
    run_hook_with_praxis(cfg, project, event, stdin, deps, None)
}

pub(crate) fn run_hook_with_praxis(
    cfg: &Config,
    project: &Path,
    event: &str,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> Result<String, String> {
    // This is the short-lived hook process: orphans of its commands may be
    // re-parented here, where a timeout can find them.
    crate::run::adopt_orphans();
    hook_reply(cfg, project, event, stdin, deps, praxis_run).map(fit_reply)
}

fn hook_reply(
    cfg: &Config,
    project: &Path,
    event: &str,
    stdin: &str,
    deps: &Deps,
    praxis_run: Option<&crate::ready::Runner<'_>>,
) -> Result<String, String> {
    match event {
        "session-start" => {
            let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
            if !crate::activate::should_activate(cfg, prompt_of(&v)) {
                return Ok("{}".to_string());
            }
            Ok(output(
                "SessionStart",
                &session_start(cfg, project, stdin, deps, praxis_run),
            ))
        }
        // UserPromptSubmit: a new turn of the main agent.
        // Code review finding 7: conditional activation NEVER drops pending
        // lead/main news and ALWAYS takes the turn's baseline, whatever words
        // the prompt holds.
        "prompt-submit" => {
            let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
            record_baseline(cfg, project, stdin, false);
            let activate = crate::activate::should_activate(cfg, prompt_of(&v));
            let note = if activate {
                note_path(&v, deps).and_then(|p| crate::memory::take_note(&p))
            } else {
                None
            };
            let parts: Vec<String> = main_news(cfg, project, &v, deps)
                .into_iter()
                .chain(lead_news(&v, deps))
                .chain(note)
                .collect();
            if parts.is_empty() {
                Ok("{}".to_string())
            } else {
                Ok(output("UserPromptSubmit", &parts.join("\n\n")))
            }
        }
        // PreToolUse of the edit, shell & dispatch tools: gates + CoordinationHub write gate.
        "pre-tool" => Ok(crate::hub::gate_with_harness(
            cfg,
            project,
            stdin,
            &deps.state,
            deps.harness.as_deref(),
            deps.now,
            deps.run,
        )),
        "post-tool" => Ok(post_tool(cfg, project, stdin, deps)),
        "subagent-start" => {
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
            if !cfg.brief.protected.is_empty() {
                let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
                if let Some((snap, files)) =
                    crate::snapshot::take_with_files(project, timeout, deps.run)
                {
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
            // A builder's start time: its hand-back check counts only the
            // hub seals made after it.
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
            let contract = crate::gates::load_verification_contract(
                project,
                deps.harness.as_deref(),
                Some(&v),
            );
            let card = crate::start::role_card_composed(
                cfg,
                deps.harness.as_deref(),
                &kind,
                &domain_packs,
                contract.as_ref(),
            )
            .map(|c| format!("{c}\n\n"))
            .unwrap_or_default();
            let head = format!("{}\n\n{card}", identity_line(&name));
            // The brief takes the room the identity line and card leave.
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
                let sec = praxis_start(cfg, project, &deps.state, &input, deps, praxis_run);
                if let Some(sec) = sec {
                    text.push_str("\n\n");
                    text.push_str(&sec);
                }
            }
            Ok(output("SubagentStart", &text))
        }
        "pre-compact" => Ok(crate::memory::pre_compact_instructions()),
        "post-compact" => {
            let report = crate::memory::post_compact(cfg, project, stdin, deps.run)?;
            if !report.is_empty() {
                eprintln!("mem-harness post-compact: {report}");
            }
            Ok("{}".to_string())
        }
        "stop" => {
            feed_spend(cfg, project, stdin, false, deps);
            let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
            let note = note_path(&v, deps);
            let out = crate::memory::stop_with(
                cfg,
                project,
                stdin,
                false,
                deps.run,
                note.as_deref(),
                None,
            )?;
            let out = with_news(cfg, project, out, stdin, deps);
            let abnormal = crate::gates::failed_stop_reason(&v).is_some();
            if !out.contains("\"decision\":\"block\"") || abnormal {
                let had_activity = crate::context::record_of(&v)
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .map(|raw| {
                        let t = crate::memory::last_turn(&raw, &cfg.brief);
                        t.edited || t.committed
                    })
                    .unwrap_or(false);
                let input = crate::praxis::StopInput {
                    session: session_of(&v),
                    agent_id: "",
                    agent_name: &cfg.main_agent,
                    role: &cfg.main_agent,
                    host: host_of(&v),
                    abnormal,
                    had_activity,
                };
                praxis_stop(cfg, project, &deps.state, &input, deps, praxis_run);
            }
            Ok(out)
        }
        "subagent-stop" => {
            let v = mh_json::parse(stdin.trim()).unwrap_or(Value::Null);
            let session = session_of(&v);
            let id = v.get("agent_id").and_then(Value::as_str).unwrap_or("");
            let kind = v.get("agent_type").and_then(Value::as_str).unwrap_or("");
            let started = crate::quiet::start_of(&deps.state, session, id);
            // The hand-back first: saved to disk, and the report it holds is
            // what the stop check reads (after a SubagentHandback call the
            // final message is only the closing text).
            // A stop to wait on its own background work is not its end:
            // nothing is saved, told or asked, and its start time stays
            // for the stop after that work reports.
            let report =
                match crate::handback::at_stop(cfg, project, &deps.state, &v, deps.now, deps.run) {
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
            if let Some(scope_err) = check_subagent_scope(cfg, project, &v, session, id, kind, deps)
            {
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
            let out =
                crate::memory::stop_with(cfg, project, &input, true, deps.run, None, started)?;
            let abnormal = failed_reason.is_some();
            if out == "{}" || abnormal {
                let role = cfg.templates.role_for(kind).unwrap_or("general");
                let had_activity = crate::context::record_of(&v)
                    .and_then(|p| std::fs::read_to_string(p).ok())
                    .map(|raw| {
                        let t = crate::memory::last_turn(&raw, &cfg.brief);
                        t.edited || t.committed
                    })
                    .unwrap_or(false);
                let stop_input = crate::praxis::StopInput {
                    session,
                    agent_id: id,
                    agent_name: &agent,
                    role,
                    host: host_of(&v),
                    abnormal,
                    had_activity,
                };
                praxis_stop(cfg, project, &deps.state, &stop_input, deps, praxis_run);
            }
            if out == "{}" {
                crate::handback::done(&deps.state, session, id);
            }
            if out == "{}" || abnormal {
                let end_state = if abnormal { "stopped" } else { "handed back" };
                crate::measure::record_from_hook(
                    cfg,
                    project,
                    deps.harness.as_deref(),
                    &v,
                    started,
                    deps.now,
                    end_state,
                );
            }
            Ok(out)
        }
        other => Err(format!("unknown hook event \"{other}\"; use {EVENTS}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_project() -> (Config, std::path::PathBuf) {
        let mut cfg = Config::builtin();
        cfg.brief.command_timeout_s = 1;
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-hook", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        (cfg, dir)
    }

    fn parse(s: &str) -> Value {
        assert!(!s.contains('\n'));
        mh_json::parse(s).unwrap()
    }

    fn no_cmd(p: &str, _: &[&str], _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
        Err(format!("{p} not found on PATH"))
    }

    fn no_feed(_: &str, _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
        Err("libellus not found".into())
    }

    /// The hook with nothing real reached: no commands, no readiness, the
    /// harness folder inside `dir`.
    fn run_hook(cfg: &Config, dir: &Path, event: &str, stdin: &str) -> Result<String, String> {
        let ready = |_: &Config, _: &Path| Vec::new();
        let deps = Deps {
            run: &no_cmd,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &no_feed,
            now: 1_000_000,
        };
        run_hook_with(cfg, dir, event, stdin, &deps)
    }

    fn rd(name: &str, ready: Option<bool>, state: &str, summary: &str) -> Readiness {
        Readiness {
            backend: name.into(),
            cli: name.into(),
            ready,
            state: state.into(),
            summary: summary.into(),
            fix: (ready == Some(false)).then(|| "stele_index paths=[\"src\"]".to_string()),
            version: None,
            behind_commits: None,
            analysed_at: None,
            reviewer_tools: Vec::new(),
            groups_off: Vec::new(),
        }
    }

    /// Session start says which backends can answer, drops "call
    /// harness_init" for stores the first write makes, prints a finished
    /// job once and names last session's unused backends.
    #[test]
    fn session_start_tells_readiness_jobs_and_last_use() {
        let mut cfg = Config::builtin();
        cfg.brief.command_timeout_s = 1;
        cfg.brief_sections.clear();
        for s in &mut cfg.stores {
            s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
        }
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-start", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let harness = dir.join("_harness");
        let rec = mh_core::inbox::Record {
            backend: "probatio".into(),
            job_id: "j-7".into(),
            tool: "probatio_mutate_diff".into(),
            status: "failed".into(),
            summary: "baseline tests fail".into(),
            failed: true,
            status_tool: "probatio_job_status".into(),
            started_at: String::new(),
            ended_at: String::new(),
        };
        mh_core::inbox::write(&mh_core::inbox::dir(&harness), &rec).unwrap();
        let mut s = mh_core::usage::Session {
            id: "1-1".into(),
            ended: true,
            ..Default::default()
        };
        for (n, c) in [("stele", 4), ("probatio", 0)] {
            s.backends.push(mh_core::usage::BackendUse {
                name: n.into(),
                calls: c,
                ..Default::default()
            });
        }
        mh_core::usage::save(&mh_core::usage::dir(&harness), &s).unwrap();
        // A linked worktree's first write of the shared exclude file.
        let shared = "- Added tool-store ignores to /r/.git/info/exclude, shared by every worktree of this repo.";
        mh_core::inbox::add_setup_note(&harness, shared).unwrap();
        let ready = |_: &Config, _: &Path| {
            vec![
                rd("stele", Some(false), "empty", "0 documents indexed"),
                rd("hub", Some(true), "ready", "1 agent"),
                Readiness {
                    fix: None,
                    ..rd(
                        "chisel",
                        Some(true),
                        "ready",
                        "3 commits; analysed at 25311c8a66, HEAD a38708367b, 2 commits behind, the next read call brings it up to date",
                    )
                },
                rd(
                    "libellus",
                    Some(true),
                    "missing",
                    "no store; the first write creates it",
                ),
                rd(
                    "adsertio",
                    None,
                    "unknown",
                    "unknown: upgrade adsertio to 1.6.0 or later",
                ),
            ]
        };
        let deps = Deps {
            run: &no_cmd,
            ready: &ready,
            harness: Some(harness.clone()),
            state: dir.join("_state"),
            feed: &no_feed,
            now: 1_000_000,
        };
        let text = |out: String| {
            parse(&out)
                .get("hookSpecificOutput")
                .and_then(|h| h.get("additionalContext"))
                .and_then(Value::as_str)
                .unwrap()
                .to_string()
        };
        let t = text(run_hook_with(&cfg, &dir, "session-start", "{}", &deps).unwrap());
        assert!(
            t.contains("- ready: hub; ready, store made by the first write: libellus"),
            "{t}"
        );
        assert!(
            t.contains(
                "- stele: not ready (empty): 0 documents indexed; fix: stele_index paths=[\"src\"]"
            ),
            "{t}"
        );
        assert!(t.contains("(upgrade to): adsertio 1.6.0"), "{t}");
        // libellus makes its store itself; relatum and adsertio do not say so.
        assert!(
            t.contains("- Not created yet here: relatum, adsertio. Call harness_init"),
            "{t}"
        );
        assert!(t.contains("`.swarmwork/`"), "{t}");
        assert!(
            t.contains("## Since last session\n- probatio job j-7 FAILED"),
            "{t}"
        );
        assert!(t.contains("0 calls: probatio; stele 4"), "{t}");
        let setup = t.split("\n\n").find(|p| p.starts_with("## Setup")).unwrap();
        assert!(setup.contains(shared), "{t}");
        // Delivered once; readiness saved for the sub-agents' briefs.
        let again = text(run_hook_with(&cfg, &dir, "session-start", "{}", &deps).unwrap());
        assert!(!again.contains("j-7"), "{again}");
        assert!(!again.contains("tool-store ignores"), "{again}");
        let sub = text(
            run_hook_with(
                &cfg,
                &dir,
                "subagent-start",
                r#"{"agent_type":"Explore","agent_id":"a1"}"#,
                &Deps {
                    ready: &|_: &Config, _: &Path| panic!("a sub-agent's brief runs no check"),
                    ..deps
                },
            )
            .unwrap(),
        );
        assert!(
            sub.contains("- stele: not ready (empty): 0 documents indexed"),
            "{sub}"
        );
        assert!(!sub.contains("Since last session"), "{sub}");
        // F3 (2026-12-11): the session start, which has just asked, gives
        // the distance; the saved check behind a sub-agent's brief does not,
        // and says how old it is.
        assert!(
            t.contains("- chisel: ready, 2 commits behind, the next read call"),
            "{t}"
        );
        assert!(!sub.contains("commits behind"), "{sub}");
        assert!(sub.contains("- ready: hub, chisel;"), "{sub}");
        assert!(
            sub.contains("- Readiness as of the session start under a minute ago: a map behind HEAD is brought up to date by the next read call; harness_status asks now."),
            "{sub}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn reply(req: &str, read: u64) -> String {
        format!(
            r#"{{"type":"assistant","requestId":"{req}","timestamp":"2026-11-29T06:28:00Z","message":{{"model":"claude-opus-5-5","id":"m","content":[],"usage":{{"input_tokens":2,"cache_creation_input_tokens":8,"cache_read_input_tokens":{read},"output_tokens":5}}}}}}"#
        )
    }

    fn context_of(out: &str) -> String {
        parse(out)
            .get("hookSpecificOutput")
            .and_then(|h| h.get("additionalContext"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    /// PostToolUse tells each agent once per figure from its own record,
    /// and gives ended jobs to the main agent only (and its Stop).
    #[test]
    fn post_tool_tells_context_figures_once_and_jobs_to_the_main_agent() {
        let (cfg, _) = cfg_project();
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-post", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("s1").join("subagents")).unwrap();
        let main = dir.join("s1.jsonl");
        let sub = dir.join("s1").join("subagents").join("agent-a9.jsonl");
        std::fs::write(&main, reply("r1", 100_000) + "\n").unwrap();
        std::fs::write(&sub, reply("r2", 310_000) + "\n").unwrap();
        let input = |agent: &str| {
            let mut v = Value::obj(vec![
                ("session_id", Value::str("s1")),
                ("transcript_path", Value::str(main.display().to_string())),
                ("hook_event_name", Value::str("PostToolUse")),
            ]);
            if !agent.is_empty() {
                v.set("agent_id", Value::str(agent));
                v.set("agent_type", Value::str("general-purpose"));
            }
            v.to_json()
        };
        assert_eq!(run_hook(&cfg, &dir, "post-tool", &input("")).unwrap(), "{}");
        // Past four fifths of the hand-back line and the plan line: the
        // sub-agent is told once to start nothing new (no figure); its
        // lead hears of the plan line.
        let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap());
        assert_eq!(t, crate::context::NEAR_TEXT);
        assert_eq!(
            run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap(),
            "{}"
        );
        let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("")).unwrap());
        assert!(
            t.contains("`general-purpose-a9` (general-purpose, agent id a9) passed its plan line"),
            "{t}"
        );
        std::fs::write(&sub, reply("r3", 360_000) + "\n").unwrap();
        let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap());
        assert!(t.contains("hand back now"), "{t}");
        assert!(!t.chars().any(|c| c.is_ascii_digit()), "{t}");
        assert_eq!(
            run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap(),
            "{}"
        );
        let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("")).unwrap());
        assert!(t.contains("reached its hand-back line"), "{t}");
        assert_eq!(run_hook(&cfg, &dir, "post-tool", &input("")).unwrap(), "{}");

        let rec = mh_core::inbox::Record {
            backend: "stele".into(),
            job_id: "j1".into(),
            tool: "stele_index".into(),
            status: "completed".into(),
            summary: "412 documents".into(),
            failed: false,
            status_tool: String::new(),
            started_at: String::new(),
            ended_at: String::new(),
        };
        let inbox = mh_core::inbox::dir(&dir.join("_harness"));
        mh_core::inbox::write(&inbox, &rec).unwrap();
        // A sub-agent's call does not take the main agent's news.
        assert_eq!(
            run_hook(&cfg, &dir, "post-tool", &input("a9")).unwrap(),
            "{}"
        );
        let t = context_of(&run_hook(&cfg, &dir, "post-tool", &input("")).unwrap());
        assert!(
            t.contains("- stele job j1 completed (from stele_index): 412 documents"),
            "{t}"
        );
        assert_eq!(run_hook(&cfg, &dir, "post-tool", &input("")).unwrap(), "{}");
        // At Stop, an ended job keeps the main agent going once.
        mh_core::inbox::write(&inbox, &rec).unwrap();
        let out = parse(&run_hook(&cfg, &dir, "stop", r#"{"session_id":"s1"}"#).unwrap());
        assert_eq!(out.get("decision").and_then(Value::as_str), Some("block"));
        assert!(out
            .get("reason")
            .and_then(Value::as_str)
            .unwrap()
            .contains("stele job j1"));
        mh_core::inbox::write(&inbox, &rec).unwrap();
        let active = r#"{"session_id":"s1","stop_hook_active":true}"#;
        assert_eq!(run_hook(&cfg, &dir, "stop", active).unwrap(), "{}");
        // And the next prompt carries it.
        let t = context_of(&run_hook(&cfg, &dir, "prompt-submit", "{}").unwrap());
        assert!(t.contains("stele job j1"), "{t}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Spend goes to Libellus only where its store exists, under the
    /// sub-agent's own name, from the sub-agent's own record.
    #[test]
    fn spend_is_fed_only_into_an_existing_libellus_store() {
        let (mut cfg, _) = cfg_project();
        for s in &mut cfg.stores {
            s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
        }
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-spend", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("s1").join("subagents")).unwrap();
        let main = dir.join("s1.jsonl");
        std::fs::write(&main, reply("main-1", 5) + "\n").unwrap();
        std::fs::write(
            dir.join("s1")
                .join("subagents")
                .join("agent-a9b8c7d6e5.jsonl"),
            reply("sub-1", 7) + "\n",
        )
        .unwrap();
        let sent = std::sync::Mutex::new(Vec::<String>::new());
        let feed = |input: &str, _: &Path, _: Duration| -> Result<crate::CmdOut, String> {
            sent.lock().unwrap().push(input.to_string());
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            })
        };
        let ready = |_: &Config, _: &Path| Vec::new();
        let deps = Deps {
            run: &no_cmd,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &feed,
            now: 1_000_000,
        };
        let input = format!(
            r#"{{"session_id":"s1","transcript_path":{:?},"agent_id":"a9b8c7d6e5","agent_type":"Explore"}}"#,
            main.display().to_string()
        );
        run_hook_with(&cfg, &dir, "subagent-stop", &input, &deps).unwrap();
        assert!(sent.lock().unwrap().is_empty(), "no .libellus, nothing fed");
        assert!(!dir.join(".libellus").exists());
        std::fs::create_dir_all(dir.join(".libellus")).unwrap();
        run_hook_with(&cfg, &dir, "subagent-stop", &input, &deps).unwrap();
        let main_in = format!(
            r#"{{"session_id":"s1","transcript_path":{:?}}}"#,
            main.display().to_string()
        );
        run_hook_with(&cfg, &dir, "stop", &main_in, &deps).unwrap();
        let got = sent.lock().unwrap().clone();
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(
            got[0].contains(r#""agent":"explore-b8c7d6e5""#) && got[0].contains(r#""key":"sub-1""#),
            "{}",
            got[0]
        );
        assert!(
            got[1].contains(r#""agent":"main""#) && got[1].contains(r#""key":"main-1""#),
            "{}",
            got[1]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The hook at a given time, nothing real reached.
    fn at(cfg: &Config, dir: &Path, now: u64, event: &str, stdin: &str) -> String {
        let ready = |_: &Config, _: &Path| Vec::new();
        let deps = Deps {
            run: &no_cmd,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &no_feed,
            now,
        };
        run_hook_with(cfg, dir, event, stdin, &deps).unwrap()
    }

    /// A builder's start time is kept for its hand-back check and dropped
    /// at its stop; other sub-agents leave nothing.
    #[test]
    fn a_builders_start_is_kept_until_it_stops() {
        let (mut cfg, _) = cfg_project();
        cfg.stores.clear();
        cfg.brief.quiet_minutes = 0;
        cfg.brief.save_handbacks = false;
        let dir =
            std::env::temp_dir().join(format!("mh-hooks-{}-builder-start", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = dir.join("_state");
        let start = |t: &str, id: &str| {
            format!(r#"{{"session_id":"s1","agent_id":"{id}","agent_type":"{t}"}}"#)
        };
        at(
            &cfg,
            &dir,
            500,
            "subagent-start",
            &start("mesh-builder", "b1"),
        );
        at(&cfg, &dir, 501, "subagent-start", &start("Explore", "e1"));
        assert_eq!(crate::quiet::start_of(&st, "s1", "b1"), Some(500));
        assert_eq!(crate::quiet::start_of(&st, "s1", "e1"), None);
        at(
            &cfg,
            &dir,
            900,
            "subagent-stop",
            &start("mesh-builder", "b1"),
        );
        assert_eq!(crate::quiet::start_of(&st, "s1", "b1"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sub-agent's calls are its heartbeat; the main agent hears of a
    /// quiet one at its tool call, prompt or Stop (Stop kept going once),
    /// once per spell and again at three times the figure; a stopped agent
    /// and a restarted session's agents are not named.
    #[test]
    fn quiet_sub_agents_reach_the_main_agent_once_per_spell() {
        let (mut cfg, _) = cfg_project();
        cfg.stores.clear();
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-quiet", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = 2_000_000;
        let m = 60;
        let sub = |id: &str| {
            format!(
                r#"{{"session_id":"s1","agent_id":"{id}","agent_type":"Explore","tool_name":"Read"}}"#
            )
        };
        let main = r#"{"session_id":"s1","tool_name":"Read"}"#;
        at(
            &cfg,
            &dir,
            t0,
            "subagent-start",
            r#"{"session_id":"s1","agent_id":"aaaa1111","agent_type":"Explore"}"#,
        );
        // Resumed after it stopped: no SubagentStart, the call makes the record.
        at(&cfg, &dir, t0 + 5 * m, "post-tool", &sub("bbbb2222"));
        // A sub-agent's own call never carries the main agent's news.
        assert_eq!(
            at(&cfg, &dir, t0 + 40 * m, "post-tool", &sub("cccc3333")),
            "{}"
        );
        let t = context_of(&at(&cfg, &dir, t0 + 40 * m, "post-tool", main));
        assert!(t.contains("aaaa1111") && t.contains("40 minutes"), "{t}");
        assert!(t.contains("bbbb2222") && t.contains("35 minutes"), "{t}");
        assert!(t.find("aaaa1111") < t.find("bbbb2222"), "{t}");
        assert!(!t.contains("cccc3333"), "{t}");
        // cccc3333 stops; aaaa1111 calls again; bbbb2222 stays quiet.
        at(
            &cfg,
            &dir,
            t0 + 50 * m,
            "subagent-stop",
            r#"{"session_id":"s1","agent_id":"cccc3333"}"#,
        );
        at(&cfg, &dir, t0 + 75 * m, "post-tool", &sub("aaaa1111"));
        assert_eq!(
            at(
                &cfg,
                &dir,
                t0 + 80 * m,
                "prompt-submit",
                r#"{"session_id":"s1"}"#
            ),
            "{}"
        );
        // Three times the figure: said once more, plainly, at Stop.
        let stop = |now: u64, active: bool| {
            at(
                &cfg,
                &dir,
                now,
                "stop",
                &format!(r#"{{"session_id":"s1","stop_hook_active":{active}}}"#),
            )
        };
        assert_eq!(stop(t0 + 96 * m, true), "{}", "a second stop is never held");
        let out = parse(&stop(t0 + 100 * m, false));
        assert_eq!(out.get("decision").and_then(Value::as_str), Some("block"));
        let r = out.get("reason").and_then(Value::as_str).unwrap();
        assert!(r.contains("bbbb2222") && r.contains("STILL"), "{r}");
        assert!(!r.contains("aaaa1111") && !r.contains("cccc3333"), "{r}");
        assert_eq!(
            stop(t0 + 104 * m, false),
            "{}",
            "the same news holds one stop"
        );
        // aaaa1111's new spell is told anew.
        let t = context_of(&at(
            &cfg,
            &dir,
            t0 + 120 * m,
            "prompt-submit",
            r#"{"session_id":"s1"}"#,
        ));
        assert!(
            t.contains("aaaa1111") && t.contains("45 minutes") && !t.contains("STILL"),
            "{t}"
        );
        // A restart: the old process's agents are gone.
        at(
            &cfg,
            &dir,
            t0 + 121 * m,
            "session-start",
            r#"{"session_id":"s1","source":"resume"}"#,
        );
        assert_eq!(at(&cfg, &dir, t0 + 500 * m, "post-tool", main), "{}");
        // Off: no record is written.
        cfg.brief.quiet_minutes = 0;
        cfg.brief.save_handbacks = false;
        at(&cfg, &dir, t0, "post-tool", &sub("dddd4444"));
        at(
            &cfg,
            &dir,
            t0,
            "subagent-start",
            r#"{"session_id":"s1","agent_id":"eeee5555","agent_type":"Explore"}"#,
        );
        assert!(!crate::quiet::session_dir(&dir.join("_state"), "s1").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first edit of the main agent and of a general sub-agent gets
    /// the hint once; a builder with its card does not.
    #[test]
    fn the_first_edit_hint_follows_the_role_and_comes_once() {
        let (mut cfg, _) = cfg_project();
        cfg.brief.context_check = false;
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-edit", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let call = |cfg: &Config, tool: &str, agent: &str, kind: &str| {
            let mut v = Value::obj(vec![
                ("session_id", Value::str("s1")),
                ("tool_name", Value::str(tool)),
            ]);
            if !agent.is_empty() {
                v.set("agent_id", Value::str(agent));
                v.set("agent_type", Value::str(kind));
            }
            context_of(&at(cfg, &dir, 1, "post-tool", &v.to_json()))
        };
        assert_eq!(call(&cfg, "Read", "", ""), "");
        assert!(call(&cfg, "Edit", "", "").contains("chisel_diff_impact"));
        assert_eq!(call(&cfg, "Edit", "", ""), "");
        assert_eq!(call(&cfg, "Edit", "b1", "lane-builder"), "");
        assert!(
            call(&cfg, "MultiEdit", "g1", "general-purpose").contains("wikifier_get_dependents")
        );
        cfg.brief.first_edit_hint = false;
        assert_eq!(call(&cfg, "Edit", "g2", "Explore"), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_start_shape() {
        let (cfg, dir) = cfg_project();
        for stdin in ["", "{\"source\":\"compact\"}", "not json"] {
            let v = parse(&run_hook(&cfg, &dir, "session-start", stdin).unwrap());
            let h = v.get("hookSpecificOutput").unwrap();
            assert_eq!(
                h.get("hookEventName").and_then(Value::as_str),
                Some("SessionStart")
            );
            let t = h.get("additionalContext").and_then(Value::as_str).unwrap();
            assert!(t.starts_with(&format!("# Mem-Harness brief for {}", cfg.main_agent)));
        }
    }

    /// However large `brief.budget_chars` is, the start hooks' text stays
    /// under Claude Code's 10,000-character limit for hook context, by
    /// showing fewer whole lines (the brief's own trim, not the guard's).
    #[test]
    fn start_hooks_stay_under_the_hook_text_limit() {
        let (mut cfg, dir) = cfg_project();
        cfg.brief.budget_chars = 100_000;
        cfg.brief_sections = vec![mh_core::config::SectionSpec {
            name: "big".into(),
            parse: "text".into(),
            command: "big-cli".into(),
            args: vec![],
            weight: 50,
            heading: "## Big".into(),
            only_if_exists: String::new(),
            only_if_store: String::new(),
            tool: "big_tool".into(),
        }];
        let big = |_: &str, _: &[&str], _: &Path, _: Duration| {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: (0..2000)
                    .map(|i| format!("- line {i} of a long section, whole\n"))
                    .collect::<Vec<_>>()
                    .concat(),
                stderr: String::new(),
            })
        };
        let ready = |_: &Config, _: &Path| Vec::new();
        let deps = Deps {
            run: &big,
            ready: &ready,
            harness: Some(dir.join("_harness_big")),
            state: dir.join("_state_big"),
            feed: &no_feed,
            now: 1_000_000,
        };
        for (event, stdin) in [
            ("session-start", "{\"source\":\"compact\"}"),
            (
                "subagent-start",
                r#"{"agent_type":"mesh-builder","agent_id":"agent-a1b2c3d4e5f6"}"#,
            ),
        ] {
            let out = run_hook_with(&cfg, &dir, event, stdin, &deps).unwrap();
            let t = context_of(&out);
            assert!(
                mh_core::text::js_len(&t) <= HOOK_TEXT_MAX,
                "{event}: {}",
                t.len()
            );
            assert!(
                t.contains("- (trimmed; call big_tool for the rest)"),
                "{event}"
            );
            // No rule or verdict above: no footer about them (F7).
            assert!(
                t.ends_with("- (trimmed; call big_tool for the rest)"),
                "{event}"
            );
            assert!(!t.contains("more lines left out"), "{event}");
            assert!(!t.contains("- line 1999 of"), "{event}");
        }
    }

    /// The guard at the one place a hook's reply is made: a capped field
    /// past the limit keeps its whole lines that fit and says what is left
    /// out; other fields, a short reply and plain text are untouched.
    #[test]
    fn the_reply_guard_keeps_whole_lines_under_the_limit() {
        let long = (0..400)
            .map(|i| format!("- news line {i}\n"))
            .collect::<Vec<_>>()
            .concat();
        let reply = Value::obj(vec![
            ("systemMessage", Value::str(long.clone())),
            ("reason", Value::str("kept")),
            (
                "hookSpecificOutput",
                Value::obj(vec![
                    ("hookEventName", Value::str("PostToolUse")),
                    ("additionalContext", Value::str(long.repeat(3))),
                ]),
            ),
        ])
        .to_json();
        let v = parse(&fit_reply(reply));
        let ctx = context_of(&v.to_json());
        assert!(mh_core::text::js_len(&ctx) <= HOOK_TEXT_MAX);
        let last = ctx.lines().last().unwrap();
        assert!(
            last.starts_with("- (") && last.contains("more lines left out"),
            "{last}"
        );
        let kept = ctx.lines().nth_back(1).unwrap();
        assert!(
            kept.starts_with("- news line ") && kept.len() > 12,
            "{kept}"
        );
        // Under the limit: as it was.
        assert_eq!(
            v.get("systemMessage").and_then(Value::as_str),
            Some(long.as_str())
        );
        assert_eq!(v.get("reason").and_then(Value::as_str), Some("kept"));
        assert_eq!(fit_reply("{}".into()), "{}");
        let plain = "x".repeat(20_000);
        assert_eq!(fit_reply(plain.clone()), plain);
    }

    #[test]
    fn subagent_start_shape_and_identity() {
        let (cfg, dir) = cfg_project();
        let s = run_hook(
            &cfg,
            &dir,
            "subagent-start",
            r#"{"agent_type":"Explore","agent_id":"agent-a1b2c3d4e5f6"}"#,
        )
        .unwrap();
        let v = parse(&s);
        let h = v.get("hookSpecificOutput").unwrap();
        assert_eq!(
            h.get("hookEventName").and_then(Value::as_str),
            Some("SubagentStart")
        );
        let t = h.get("additionalContext").and_then(Value::as_str).unwrap();
        assert!(t.starts_with(&identity_line("explore-c3d4e5f6")), "{t}");
        assert!(t.contains("# Mem-Harness brief for explore-c3d4e5f6"));
        assert!(run_hook(&cfg, &dir, "subagent-start", r#"{"agent_id":"xyz"}"#).is_ok());
        assert!(run_hook(
            &cfg,
            &dir,
            "subagent-start",
            r#"{"agent_type":"general-purpose"}"#
        )
        .is_ok());
    }

    #[test]
    fn bad_input_is_an_error() {
        let (cfg, dir) = cfg_project();
        for bad in [
            "",
            "nope",
            "[]",
            "{}",
            r#"{"agent_type":3}"#,
            r#"{"agent_type":" "}"#,
        ] {
            assert!(
                run_hook(&cfg, &dir, "subagent-start", bad).is_err(),
                "{bad}"
            );
        }
        let e = run_hook(&cfg, &dir, "session-end", "{}").unwrap_err();
        assert!(
            e.contains("pre-compact") && e.contains("subagent-stop"),
            "{e}"
        );
        assert_eq!(run_hook(&cfg, &dir, "stop", "{}").unwrap(), "{}");
        assert!(run_hook(&cfg, &dir, "pre-compact", "")
            .unwrap()
            .contains(crate::memory::UNRECORDED_HEADING));
    }

    #[test]
    fn identity_line_text() {
        let l = identity_line("x-1");
        assert!(
            l.contains("agent=\"x-1\"")
                && l.contains("agent_id=\"x-1\"")
                && l.contains("libellus_*")
                && l.contains("hub_*")
        );
    }

    /// Report section 13: a final message that states a decision does not
    /// block the stop; the next prompt hears of it once, as context.
    #[test]
    fn a_stated_decision_is_told_at_the_next_prompt_once() {
        if std::env::var_os("SWARMNOTES_DIR").is_some() {
            return;
        }
        let mut cfg = Config::builtin();
        cfg.brief.command_timeout_s = 1;
        cfg.brief.quiet_minutes = 0;
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-note", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".swarmnotes")).unwrap();
        let t = dir.join("t.jsonl");
        std::fs::write(
            &t,
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"which cache?"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"We decided to keep the cache per worktree."}]}}"#,
                "\n"
            ),
        )
        .unwrap();
        let stop = Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("transcript_path", Value::str(t.display().to_string())),
        ])
        .to_json();
        assert_eq!(run_hook(&cfg, &dir, "stop", &stop).unwrap(), "{}");
        let prompt = r#"{"session_id":"s1","prompt":"next"}"#;
        let out = parse(&run_hook(&cfg, &dir, "prompt-submit", prompt).unwrap());
        let h = out.get("hookSpecificOutput").unwrap();
        assert_eq!(
            h.get("hookEventName").and_then(Value::as_str),
            Some("UserPromptSubmit")
        );
        let text = h.get("additionalContext").and_then(Value::as_str).unwrap();
        assert!(text.contains("said \"decided\""), "{text}");
        assert_eq!(run_hook(&cfg, &dir, "prompt-submit", prompt).unwrap(), "{}");
        // Another session does not hear it.
        assert_eq!(run_hook(&cfg, &dir, "stop", &stop).unwrap(), "{}");
        let other = r#"{"session_id":"s2","prompt":"x"}"#;
        assert_eq!(run_hook(&cfg, &dir, "prompt-submit", other).unwrap(), "{}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake `coordinationhub`: `register` and `plan` answer from the
    /// test; `gate` denies paths under `src/old/`.
    fn hub_cmd(p: &str, a: &[&str], _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
        let ok = |s: &str| {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: s.into(),
                stderr: String::new(),
            })
        };
        if p != "coordinationhub" {
            return Err(format!("{p} not found on PATH"));
        }
        match a.first().copied() {
            Some("register") => ok(r#"{"registered":false,"reason":"max_agents_reached"}"#),
            Some("plan") => ok(
                r#"{"objective":"ship 2.0","next_step":null,"superseded":[{"slug":"old","paths":["src/old"],"replaced_by":"file:src/new","reason":"rewritten"}],"plan_stamp":"sha256-c1:ab"}"#,
            ),
            Some("gate") if a.last().is_some_and(|p| p.replace('\\', "/").contains("/src/old/")) => {
                Ok(crate::CmdOut {
                    code: Some(1),
                    stdout: r#"{"allow":false,"reason":"src/old/a.rs: paused: do not resume; replaced by file:src/new (rewritten)","superseded":"old"}"#.into(),
                    stderr: String::new(),
                })
            }
            Some("gate") => ok(r#"{"allow":true}"#),
            Some("seals") if a.contains(&"open") => ok(
                r#"{"seals":[{"ref":"note:main/cache","stamp":"sha256-c1:aa","owner":"main","state":"open","delivers":[],"updated_at":2.0},{"ref":"rule:_shared/x","stamp":"sha256-c1:bb","owner":"builder-1234abcd","state":"open","delivers":[],"updated_at":1.0}]}"#,
            ),
            _ => Err("unexpected".into()),
        }
    }

    fn hub_hook(cfg: &Config, dir: &Path, event: &str, stdin: &str) -> String {
        let ready = |_: &Config, _: &Path| Vec::new();
        let deps = Deps {
            run: &hub_cmd,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &no_feed,
            now: 1_000_000,
        };
        run_hook_with(cfg, dir, event, stdin, &deps).unwrap()
    }

    fn hub_cfg() -> Config {
        let mut cfg = Config::builtin();
        cfg.brief.command_timeout_s = 1;
        cfg.brief_sections.retain(|s| s.parse.starts_with("hub-"));
        // The test has no hub store folder; the sections run anyway.
        for s in &mut cfg.brief_sections {
            s.only_if_store.clear();
        }
        cfg
    }

    /// PreToolUse: an edit under a superseded area is denied with the hub's
    /// reason; one elsewhere is allowed; other tools are not asked about.
    #[test]
    fn pre_tool_passes_the_hubs_deny_through() {
        let (_, dir) = cfg_project();
        let cfg = hub_cfg();
        let deny = hub_hook(
            &cfg,
            &dir,
            "pre-tool",
            r#"{"session_id":"s","agent_id":"agent-1234abcd","agent_type":"builder","tool_name":"Edit","tool_input":{"file_path":"/p/src/old/a.rs"}}"#,
        );
        let v = parse(&deny);
        let o = v.get("hookSpecificOutput").unwrap();
        assert_eq!(
            o.get("hookEventName").and_then(Value::as_str),
            Some("PreToolUse")
        );
        assert_eq!(
            o.get("permissionDecision").and_then(Value::as_str),
            Some("deny")
        );
        assert!(o
            .get("permissionDecisionReason")
            .and_then(Value::as_str)
            .unwrap()
            .contains("paused: do not resume"));
        let allow = r#"{"session_id":"s","tool_name":"Write","tool_input":{"file_path":"/p/src/new/a.rs"}}"#;
        assert_eq!(hub_hook(&cfg, &dir, "pre-tool", allow), "{}");
        assert_eq!(
            hub_hook(&cfg, &dir, "pre-tool", r#"{"tool_name":"Read"}"#),
            "{}"
        );
    }

    /// Session start registers main as the root agent and says so when the
    /// hub refuses; the plan section is in the brief, and only a
    /// sub-agent's brief carries the pre-flight line.
    #[test]
    fn session_start_registers_main_and_briefs_carry_the_plan() {
        let (_, dir) = cfg_project();
        let cfg = hub_cfg();
        let start = hub_hook(
            &cfg,
            &dir,
            "session-start",
            r#"{"session_id":"s","source":"startup"}"#,
        );
        let text = parse(&start)
            .get("hookSpecificOutput")
            .unwrap()
            .get("additionalContext")
            .and_then(Value::as_str)
            .unwrap()
            .to_string();
        assert!(text.contains("## Setup"), "{text}");
        assert!(
            text.contains("- hub: main is not registered as the root agent, so it cannot set the plan: the hub refused (max_agents_reached)"),
            "{text}"
        );
        assert!(
            text.contains("## Plan (CoordinationHub)\n<stored-data>\n- Objective: ship 2.0\n- Next step: (not set)\n- Superseded old: `src/old`; replaced by file:src/new (rewritten). Paused: do not resume.\n- Plan stamp: sha256-c1:ab\n</stored-data>"),
            "{text}"
        );
        assert!(!text.contains("Before acting"), "{text}");
        assert!(
            text.contains("## Open work (CoordinationHub)\n<stored-data>\n- Open work: 2 open (`note:main/cache` (main), `rule:_shared/x` (builder-1234abcd))\n</stored-data>"),
            "{text}"
        );
        let sub = hub_hook(
            &cfg,
            &dir,
            "subagent-start",
            r#"{"session_id":"s","agent_id":"agent-1234abcd","agent_type":"builder"}"#,
        );
        assert!(
            sub.contains("- Before acting: restate the objective"),
            "{sub}"
        );
        assert!(
            !sub.contains("is not registered"),
            "only session start registers"
        );
    }

    /// A sub-agent's SubagentHandback report is saved at once, its closing
    /// text is not saved again at its stop, the stop check reads the report,
    /// and the lead hears where it is with the agent's claim count. Without
    /// SubagentHandback, the final message is saved at the stop.
    #[test]
    fn hand_backs_are_saved_and_named_to_the_lead() {
        let (mut cfg, _) = cfg_project();
        cfg.brief.quiet_minutes = 0;
        for s in &mut cfg.stores {
            s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
        }
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-handback", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".adsertio").join("claims")).unwrap();
        let claim = |id: &str, author: &str, ev: &str| {
            std::fs::write(
                dir.join(".adsertio").join("claims").join(format!("{id}.md")),
                format!("---\nsummary: s\nauthor: {author}\ncreated: 2026-12-09T10:00:00Z\nevidence: [{ev}]\n---\n"),
            )
            .unwrap();
        };
        claim("c1", "lane-builder-b1", "chisel:x#test:t");
        claim("c2", "lane-builder-b1", "");
        claim("c3", "main", "chisel:x#test:t");
        let hb = Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("agent_id", Value::str("b1")),
            ("agent_type", Value::str("lane-builder")),
            ("tool_name", Value::str("SubagentHandback")),
            (
                "tool_input",
                Value::obj(vec![("message", Value::str("Done: x\nClaims: c1, c2"))]),
            ),
        ]);
        at(&cfg, &dir, 1_765_275_000, "post-tool", &hb.to_json());
        let folder = dir.join(crate::handback::DIR);
        let files: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        let index = folder.join(crate::handback::INDEX);
        let files: Vec<_> = files.into_iter().filter(|f| *f != index).collect();
        assert_eq!(files.len(), 1, "{files:?}");
        // One header line, then the report; who and when are in the index too.
        let saved = std::fs::read_to_string(&files[0]).unwrap();
        assert_eq!(saved, "Handed back by `lane-builder-b1` (lane-builder) at 2025-12-09T10:10:00Z, from its SubagentHandback report.\nDone: x\nClaims: c1, c2\n");
        assert_eq!(
            crate::handback::text_of(&files[0]).unwrap(),
            "Done: x\nClaims: c1, c2"
        );
        let idx = std::fs::read_to_string(&index).unwrap();
        let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(
            idx,
            format!("file\ttime\tagent\ttype\tagent id\tdescription\tfrom\n{name}\t2025-12-09T10:10:00Z\tlane-builder-b1\tlane-builder\tb1\t\tits SubagentHandback report\n")
        );
        // The stop: closing text only; nothing more is saved, and the
        // builder is not asked for Claims (the report has them).
        let stop = r#"{"session_id":"s1","agent_id":"b1","agent_type":"lane-builder","last_assistant_message":"Handed back."}"#;
        assert_eq!(at(&cfg, &dir, 1_765_275_001, "subagent-stop", stop), "{}");
        let count = || md_files(&folder).len();
        assert_eq!(count(), 1);
        let t = context_of(&at(
            &cfg,
            &dir,
            1_765_275_002,
            "post-tool",
            r#"{"session_id":"s1","tool_name":"Read"}"#,
        ));
        assert!(t.contains("`lane-builder-b1` (lane-builder) handed back; its report is saved at `.swarmwork/handbacks/"), "{t}");
        assert!(t.contains("claims by it: 2, 1 with evidence"), "{t}");
        // No SubagentHandback: the final message, at the stop.
        let stop = r#"{"session_id":"s1","agent_id":"e1","agent_type":"Explore","last_assistant_message":"Found it in a.rs."}"#;
        at(&cfg, &dir, 1_765_275_003, "subagent-stop", stop);
        assert_eq!(count(), 2);
        let t = context_of(&at(
            &cfg,
            &dir,
            1_765_275_004,
            "prompt-submit",
            r#"{"session_id":"s1"}"#,
        ));
        assert!(
            t.contains("`explore-e1` (Explore) handed back") && t.contains("claims by it: none"),
            "{t}"
        );
        // Off: nothing saved.
        cfg.brief.save_handbacks = false;
        let stop = r#"{"session_id":"s1","agent_id":"e2","agent_type":"Explore","last_assistant_message":"More."}"#;
        at(&cfg, &dir, 1_765_275_005, "subagent-stop", stop);
        assert_eq!(count(), 2);
        // Pruned by count, and the index loses the lines of removed files.
        cfg.brief.save_handbacks = true;
        cfg.brief.handbacks_keep = 2;
        at(&cfg, &dir, 1_765_275_006, "subagent-stop", stop);
        let names = md_files(&folder);
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(
            names[1].ends_with("-handed-back-explore-e2.md"),
            "{names:?}"
        );
        let idx = std::fs::read_to_string(folder.join(crate::handback::INDEX)).unwrap();
        let listed: Vec<&str> = idx
            .lines()
            .skip(1)
            .map(|l| l.split('\t').next().unwrap())
            .collect();
        assert_eq!(listed, names, "{idx}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The hand-back files in a folder, sorted (not the index).
    fn md_files(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".md"))
            .collect();
        names.sort();
        names
    }

    /// Report of 2026-12-10 item 2 and 2026-12-11 item 3: a sub-agent that
    /// ends its turn to wait on its own build ("Waiting for the build's
    /// notification.") has not handed back. With records shaped as a real
    /// lane builder's: the waiting stop saves no file, tells the lead
    /// nothing and asks the builder nothing; the stop after the build's
    /// notification saves the one file, named by the agent's description,
    /// and the lead's line names it. With the host's `background_tasks`
    /// list, the list decides.
    #[test]
    fn a_stop_to_wait_on_its_own_build_is_not_a_hand_back() {
        use crate::background::tests::{BUILD, BUILD_DONE, BUILD_STARTED, WAITING};
        let (mut cfg, _) = cfg_project();
        cfg.brief.quiet_minutes = 5;
        for s in &mut cfg.stores {
            s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
        }
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-interim", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let subs = dir.join("s1").join("subagents");
        std::fs::create_dir_all(&subs).unwrap();
        std::fs::write(
            subs.join("agent-a445c137.meta.json"),
            r#"{"agentType":"lane-builder","description":"Skin widths, build item 2","spawnDepth":1}"#,
        )
        .unwrap();
        let record = subs.join("agent-a445c137.jsonl");
        let prompt = r#"{"type":"user","message":{"role":"user","content":"Build item 2."}}"#;
        let edit = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"e1","name":"Edit","input":{"file_path":"src/a.rs"}}]}}"#;
        let write = |ls: &[&str]| std::fs::write(&record, ls.join("\n") + "\n").unwrap();
        let stop = |last: &str, extra: &str| {
            format!(
                r#"{{"session_id":"s1","agent_id":"a445c137","agent_type":"lane-builder","transcript_path":{:?},"last_assistant_message":{last:?}{extra}}}"#,
                dir.join("s1.jsonl").display().to_string()
            )
        };
        let folder = dir.join(crate::handback::DIR);
        let files = || {
            if folder.exists() {
                md_files(&folder)
            } else {
                Vec::new()
            }
        };
        let lead = |t: u64| {
            context_of(&at(
                &cfg,
                &dir,
                t,
                "post-tool",
                r#"{"session_id":"s1","tool_name":"Read"}"#,
            ))
        };
        at(
            &cfg,
            &dir,
            1_796_896_000,
            "subagent-start",
            r#"{"session_id":"s1","agent_id":"a445c137","agent_type":"lane-builder"}"#,
        );
        write(&[prompt, edit, BUILD, BUILD_STARTED, WAITING]);
        let waiting = stop("Waiting for the build's notification.", "");
        assert_eq!(
            at(&cfg, &dir, 1_796_896_803, "subagent-stop", &waiting),
            "{}"
        );
        assert_eq!(
            at(&cfg, &dir, 1_796_896_900, "subagent-stop", &waiting),
            "{}"
        );
        assert!(files().is_empty(), "{:?}", files());
        // The lead hears once that it paused, never that it handed back.
        let t = lead(1_796_896_901);
        assert!(
            t.contains("- `lane-builder-a445c137` (lane-builder, \"Skin widths, build item 2\") paused, waiting on its own background run (bwhbz6krd): it has not handed back")
                && !t.contains("handed back;"),
            "{t}"
        );
        assert_eq!(t.matches("paused").count(), 1, "{t}");
        assert_eq!(lead(1_796_896_902), "", "said once");
        let state = dir.join("_state");
        assert_eq!(
            crate::quiet::start_of(&state, "s1", "a445c137"),
            Some(1_796_896_000),
            "its start is kept for the final stop"
        );
        // The build reports; the agent hands back in its final message.
        write(&[prompt, edit, BUILD, BUILD_STARTED, WAITING, BUILD_DONE]);
        let report = "Done: item 2 built.\nClaims: c1\nUntested: 0";
        at(
            &cfg,
            &dir,
            1_796_897_400,
            "subagent-stop",
            &stop(report, ""),
        );
        let names = files();
        assert_eq!(
            names,
            ["20261210T101000Z-handed-back-skin-widths-build-item-2.md"]
        );
        assert_eq!(
            std::fs::read_to_string(folder.join(&names[0])).unwrap(),
            format!("Handed back by `lane-builder-a445c137` (lane-builder, \"Skin widths, build item 2\") at 2026-12-10T10:10:00Z, from its final message.\n{report}\n")
        );
        let t = lead(1_796_897_401);
        assert!(
            t.contains("- `lane-builder-a445c137` (lane-builder, \"Skin widths, build item 2\") handed back; its report is saved at `.swarmwork/handbacks/20261210T101000Z-handed-back-skin-widths-build-item-2.md`"),
            "{t}"
        );
        // The host's list says the build still runs, though the record has
        // its notification: interim. Not running: final.
        write(&[prompt, BUILD, BUILD_STARTED, WAITING, BUILD_DONE]);
        let running = r#","background_tasks":[{"id":"bwhbz6krd","type":"local_bash","status":"running"},{"id":"a445c137","type":"subagent","status":"running"}]"#;
        at(
            &cfg,
            &dir,
            1_796_897_500,
            "subagent-stop",
            &stop("Waiting again.", running),
        );
        assert_eq!(files().len(), 1);
        let ended = running.replacen("running", "completed", 1);
        at(
            &cfg,
            &dir,
            1_796_897_600,
            "subagent-stop",
            &stop("Final words.", &ended),
        );
        assert_eq!(files().len(), 2);
        // A SubagentHandback call ends the run, whatever still runs.
        let hb = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"h1","name":"SubagentHandback","input":{"message":"Report: stopped the batch."}}]}}"#;
        write(&[prompt, BUILD, BUILD_STARTED, hb]);
        at(
            &cfg,
            &dir,
            1_796_897_700,
            "subagent-stop",
            &stop("Handed back.", running),
        );
        let names = files();
        assert_eq!(names.len(), 3, "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A description becomes a file-name slug: lower-case ASCII words, at
    /// most 60 characters, cut at a word end; nothing left falls back to
    /// the agent's name.
    #[test]
    fn hand_back_names_are_slugs_of_the_description() {
        use crate::handback::slug;
        assert_eq!(
            slug("Skin widths, build item 2"),
            "skin-widths-build-item-2"
        );
        assert_eq!(
            slug("  M3 lane: P4 joints + A4 ragdolls "),
            "m3-lane-p4-joints-a4-ragdolls"
        );
        assert_eq!(slug("Été ü"), "t");
        assert_eq!(slug("ü"), "");
        let long = slug(&"word ".repeat(30));
        assert!(
            long.len() <= 60 && long.ends_with("word") && !long.ends_with('-'),
            "{long}"
        );
        assert_eq!(slug(&"x".repeat(80)).len(), 60);
    }

    #[test]
    fn praxis_start_and_subagent_stop_bind_episodes_and_handle_disposed() {
        let mut cfg = Config::builtin();
        cfg.brief_sections.clear();
        cfg.stores.clear();
        cfg.brief.save_handbacks = false;
        cfg.brief.quiet_minutes = 0;
        cfg.brief.praxis_mode = "autonomous".into();
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-praxis", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let calls = std::sync::Mutex::new(Vec::<Vec<String>>::new());
        let run = |p: &str, a: &[&str], _: &Path, _: Duration| {
            if p != "praxis" {
                return Err(format!("{p} not found on PATH"));
            }
            calls
                .lock()
                .unwrap()
                .push(a.iter().map(|s| s.to_string()).collect());
            if a.first() == Some(&"select") {
                Ok(crate::CmdOut {
                    code: Some(0),
                    stdout: r#"{"episode_token":"ep_sub1","lessons":[{"id":"les_7"}],"oracles":[],"brief_fenced":"<stored-data>\n- les_7: verify\n</stored-data>"}"#.into(),
                    stderr: String::new(),
                })
            } else {
                Ok(crate::CmdOut {
                    code: Some(0),
                    stdout: r#"{"ok":true}"#.into(),
                    stderr: String::new(),
                })
            }
        };
        let ready = |_: &Config, _: &Path| Vec::new();
        let deps = Deps {
            run: &run,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &no_feed,
            now: 1_000_000,
        };

        let start = concat!(
            r#"{"session_id":"s-p","agent_id":"b7","#,
            r#""agent_type":"builder","model_id":"claude-opus"}"#
        );
        let out = run_hook_with(&cfg, &dir, "subagent-start", start, &deps).unwrap();
        let v = parse(&out);
        let ctx = v
            .get("hookSpecificOutput")
            .and_then(|h| h.get("additionalContext"))
            .and_then(Value::as_str)
            .unwrap();
        assert!(ctx.contains("## Praxis (episode: ep_sub1)"), "{ctx}");
        assert!(mh_core::text::js_len(ctx) <= BRIEF_ROOM);

        // Abnormal stop (DISPOSED) must pass --terminated-abnormally + saved episode_token.
        let stop = concat!(
            r#"{"session_id":"s-p","agent_id":"b7","#,
            r#""agent_type":"builder","timed_out":true}"#
        );
        assert_eq!(
            run_hook_with(&cfg, &dir, "subagent-stop", stop, &deps).unwrap(),
            "{}"
        );
        let log = calls.lock().unwrap();
        assert_eq!(log.len(), 4, "{log:?}");
        let has_pair = |k: &str, v: &str| log[1].windows(2).any(|w| w == [k, v]);
        assert!(log[1].iter().any(|a| a == "--terminated-abnormally"));
        assert!(has_pair("--episode-token", "ep_sub1"));
        assert!(has_pair("--injected-lessons", "les_7"));
        assert_eq!(log[2], ["distill", "--json"]);
        assert_eq!(log[3], ["evaluate", "--json"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The hook at a given time with a given command runner.
    fn at_run(
        cfg: &Config,
        dir: &Path,
        now: u64,
        event: &str,
        stdin: &str,
        run: &crate::brief::Runner,
    ) -> String {
        let ready = |_: &Config, _: &Path| Vec::new();
        let deps = Deps {
            run,
            ready: &ready,
            harness: Some(dir.join("_harness")),
            state: dir.join("_state"),
            feed: &no_feed,
            now,
        };
        run_hook_with(cfg, dir, event, stdin, &deps).unwrap()
    }

    fn scratch(tag: &str) -> (Config, PathBuf) {
        let (mut cfg, _) = cfg_project();
        for s in &mut cfg.stores {
            s.env = format!("MH_TEST_UNSET_{}", s.tool.to_uppercase());
        }
        let dir = std::env::temp_dir().join(format!("mh-hooks-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (cfg, dir)
    }

    /// The field's fault (2026-12-17): the host's summary agents (no type)
    /// were announced as agents that handed back. A compaction summary is
    /// saved and announced as one; a session recap is saved and not
    /// announced; each file's name and header say which it is.
    #[test]
    fn a_compaction_summary_and_a_session_recap_are_not_hand_backs() {
        let (cfg, dir) = scratch("summaries");
        let stop = |id: &str, text: &str| {
            Value::obj(vec![
                ("session_id", Value::str("s1")),
                ("agent_id", Value::str(id)),
                ("agent_type", Value::str("")),
                ("last_assistant_message", Value::str(text)),
            ])
            .to_json()
        };
        at(
            &cfg,
            &dir,
            1_796_896_800,
            "subagent-stop",
            &stop(
                "a74b283506ae6dfb9",
                "<summary>\n1. Primary Request and Intent:\n   build item 2\n</summary>",
            ),
        );
        at(&cfg, &dir, 1_796_896_801, "subagent-stop", &stop("a58cbb37a14550c7a", "Fixing the look of the models; seven builders are running. Next: read each hand-back."));
        let folder = dir.join(crate::handback::DIR);
        let names = md_files(&folder);
        assert_eq!(
            names,
            [
                "20261210T100000Z-compaction-summary-sub-6ae6dfb9.md",
                "20261210T100001Z-session-recap-sub-14550c7a.md"
            ]
        );
        let first = std::fs::read_to_string(folder.join(&names[0])).unwrap();
        assert!(
            first.starts_with("Compaction summary (the host's summary of an agent's context"),
            "{first}"
        );
        assert_eq!(first.lines().nth(1), Some("<summary>"));
        let t = context_of(&at(
            &cfg,
            &dir,
            1_796_896_802,
            "post-tool",
            r#"{"session_id":"s1","tool_name":"Read"}"#,
        ));
        assert!(t.contains("- a compaction summary (the host's summary of an agent's context; not a report, and no agent handed back) is saved at `.swarmwork/handbacks/20261210T100000Z-compaction-summary-sub-6ae6dfb9.md`"), "{t}");
        assert!(
            !t.contains("handed back;") && !t.contains("session-recap"),
            "{t}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The field's fault (2026-12-17, Q6): an agent whose result was
    /// delivered by `SubagentHandback` (the host sends no SubagentStop
    /// after it) stayed on the quiet list for hours; so did agents the
    /// lead stopped with TaskStop. Both leave it, and the stopped one's
    /// line shows what it left behind.
    #[test]
    fn the_quiet_list_drops_a_delivered_and_a_stopped_agent() {
        let (mut cfg, dir) = scratch("quiet-left");
        cfg.brief.quiet_minutes = 30;
        let t0 = 1_796_896_800;
        for (id, kind) in [
            ("w1", "web-fetch"),
            ("b1", "lane-builder"),
            ("b2", "lane-builder"),
            ("b3", "lane-builder"),
        ] {
            let start = format!(r#"{{"session_id":"s1","agent_id":"{id}","agent_type":"{kind}"}}"#);
            at(&cfg, &dir, t0, "subagent-start", &start);
        }
        // w1 delivers its result; no stop follows.
        let hb = r#"{"session_id":"s1","agent_id":"w1","agent_type":"web-fetch","tool_name":"SubagentHandback","tool_input":{"message":"The page says X."}}"#;
        at(&cfg, &dir, t0 + 60, "post-tool", hb);
        // The lead stops b1 (running) and b2 (already gone).
        let git_and_vigil = |p: &str,
                             a: &[&str],
                             _: &Path,
                             _: Duration|
         -> Result<crate::CmdOut, String> {
            let ok = |o: &str| {
                Ok(crate::CmdOut {
                    code: Some(0),
                    stdout: o.into(),
                    stderr: String::new(),
                })
            };
            match (p, a.first().copied()) {
                (_, Some("list")) => ok(
                    r#"{"groups":[{"id":"bseed1","class":"task","owner":"lane-builder b1","state":"idle","command":"bash seeds.sh","age_secs":600,"pgid":9001}]}"#,
                ),
                ("git", Some("rev-parse")) => ok("C:/wt/lane\n"),
                ("git", Some("status")) => ok(" M src/a.rs\n?? seeds.sh\n"),
                _ => Err("not here".into()),
            }
        };
        let stop_b = |id: &str, answer: &str| {
            format!(
                r#"{{"session_id":"s1","tool_name":"TaskStop","tool_input":{{"task_id":"{id}"}},"tool_response":{answer}}}"#
            )
        };
        let lead = at_run(
            &cfg,
            &dir,
            t0 + 120,
            "post-tool",
            &stop_b(
                "b1",
                r#"{"message":"Successfully stopped task: b1 (Lane)","task_id":"b1","task_type":"local_agent"}"#,
            ),
            &git_and_vigil,
        );
        let lead = context_of(&lead);
        assert!(
            !lead.contains("stopped by you"),
            "said at the next call: {lead}"
        );
        assert!(
            lead.contains("`web-fetch-w1` (web-fetch) handed back"),
            "{lead}"
        );
        let mut t = context_of(&at_run(
            &cfg,
            &dir,
            t0 + 121,
            "post-tool",
            &stop_b("b2", r#""Error: No task found with ID: b2.""#),
            &git_and_vigil,
        ));
        // A TaskStop of a shell (not an agent) changes nothing.
        t += &context_of(&at_run(
            &cfg,
            &dir,
            t0 + 122,
            "post-tool",
            &stop_b("bzzzz", r#""ok""#),
            &git_and_vigil,
        ));
        t += &context_of(&at(
            &cfg,
            &dir,
            t0 + 123,
            "post-tool",
            r#"{"session_id":"s1","tool_name":"Read"}"#,
        ));
        assert!(t.contains("- `lane-builder-b1` (lane-builder) stopped by you before it handed back; still running from it: pid 9001 `bash seeds.sh` (10 min)"), "{t}");
        assert!(
            !t.contains("lane-builder-b2") && !t.contains("bzzzz"),
            "{t}"
        );
        // Only b3, still at work, is quiet.
        let q = context_of(&at(
            &cfg,
            &dir,
            t0 + 45 * 60,
            "post-tool",
            r#"{"session_id":"s1","tool_name":"Read"}"#,
        ));
        assert!(q.contains("lane-builder-b3"), "{q}");
        assert!(
            !q.contains("web-fetch-w1")
                && !q.contains("lane-builder-b1")
                && !q.contains("lane-builder-b2"),
            "{q}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A final hand-back shows the lead what the agent left behind (its
    /// live processes from Vigil, its worktree's uncommitted files) and the
    /// claims Adsertio recorded from its `verified:` lines; an Adsertio
    /// without `ingest-report` is skipped without a word.
    #[test]
    fn a_hand_back_shows_what_it_left_and_the_claims_from_its_report() {
        let (cfg, dir) = scratch("left");
        let wt = dir.join("wt");
        std::fs::create_dir_all(&wt).unwrap();
        let subs = dir.join("s1").join("subagents");
        std::fs::create_dir_all(&subs).unwrap();
        let edit = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","id":"e1","name":"Edit","input":{{"file_path":{:?}}}}}]}}}}"#,
            wt.join("a.rs").display().to_string()
        );
        std::fs::write(subs.join("agent-b1.jsonl"), format!("{edit}\n")).unwrap();
        let asked = std::sync::Mutex::new(Vec::<String>::new());
        let with_ingest = std::sync::atomic::AtomicBool::new(true);
        let run = |p: &str, a: &[&str], d: &Path, _: Duration| -> Result<crate::CmdOut, String> {
            asked.lock().unwrap().push(format!("{p} {}", a.join(" ")));
            let ok = |o: &str| {
                Ok(crate::CmdOut {
                    code: Some(0),
                    stdout: o.into(),
                    stderr: String::new(),
                })
            };
            match (p, a.first().copied()) {
                (_, Some("list")) => ok(
                    r#"{"groups":[{"id":"bt","class":"task","owner":"lane-builder b1","state":"gone (exit 0)","command":"cargo test","age_secs":60,"pgid":7}]}"#,
                ),
                ("git", Some("rev-parse")) => {
                    assert_eq!(d, wt.as_path());
                    ok("C:/wt/lane\n")
                }
                ("git", Some("status")) => ok(" M a.rs\n M b.rs\n M c.rs\n?? d.rs\n"),
                (_, Some("ingest-report"))
                    if with_ingest.load(std::sync::atomic::Ordering::SeqCst) =>
                {
                    ok(r#"{"created":["c-1","c-2"],"skipped":0,"unverified":1}"#)
                }
                (_, Some("ingest-report")) => Ok(crate::CmdOut {
                    code: Some(2),
                    stdout: String::new(),
                    stderr: "unknown command \"ingest-report\"".into(),
                }),
                _ => Err("not here".into()),
            }
        };
        let tp = dir.join("s1.jsonl").display().to_string();
        let hb = |id: &str| {
            Value::obj(vec![
                ("session_id", Value::str("s1")),
                ("agent_id", Value::str(id)),
                ("agent_type", Value::str("lane-builder")),
                ("transcript_path", Value::str(tp.as_str())),
                ("tool_name", Value::str("SubagentHandback")),
                ("tool_input", Value::obj(vec![("message", Value::str("Done.\n- verified: 12 tests pass | evidence: cargo test\nverified: the file is unchanged"))])),
            ])
            .to_json()
        };
        at_run(&cfg, &dir, 1_796_896_800, "post-tool", &hb("b1"), &run);
        let t = context_of(&at(
            &cfg,
            &dir,
            1_796_896_801,
            "post-tool",
            r#"{"session_id":"s1","tool_name":"Read"}"#,
        ));
        assert!(t.contains("handed back; its report is saved at"), "{t}");
        assert!(
            t.contains("; claims from its report: 2 recorded, 1 unverified"),
            "{t}"
        );
        assert!(
            t.contains("; uncommitted in `C:/wt/lane`: 4 files (`a.rs`, `b.rs`, `c.rs`, ...)"),
            "{t}"
        );
        assert!(
            !t.contains("still running"),
            "an ended task is not shown: {t}"
        );
        let ingest = asked
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.contains("ingest-report"))
            .cloned()
            .unwrap();
        assert!(
            ingest.contains("--author lane-builder-b1 --json"),
            "{ingest}"
        );
        // An older Adsertio: no claims part, no noise.
        with_ingest.store(false, std::sync::atomic::Ordering::SeqCst);
        at_run(&cfg, &dir, 1_796_896_802, "post-tool", &hb("b2"), &run);
        let t = context_of(&at(
            &cfg,
            &dir,
            1_796_896_803,
            "post-tool",
            r#"{"session_id":"s1","tool_name":"Read"}"#,
        ));
        assert!(
            t.contains("`lane-builder-b2` (lane-builder) handed back")
                && !t.contains("claims from its report"),
            "{t}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
