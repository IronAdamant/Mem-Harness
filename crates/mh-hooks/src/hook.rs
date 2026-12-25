//! Claude Code hook events.

#[path = "hook_news.rs"]
mod hook_news;
#[path = "hook_scope.rs"]
mod hook_scope;
#[path = "hook_subagent.rs"]
mod hook_subagent;
#[cfg(test)]
#[path = "hook_tests_core.rs"]
mod tests_core;
#[cfg(test)]
#[path = "hook_tests_handback.rs"]
mod tests_handback;
#[cfg(test)]
#[path = "hook_tests_hub.rs"]
mod tests_hub;
#[cfg(test)]
#[path = "hook_tests_quiet.rs"]
mod tests_quiet;

pub(crate) use hook_news::praxis_stop;

use crate::ready::Readiness;
use hook_news::{
    feed_spend, host_of, lead_news, main_news, note_path, post_tool, prompt_of, real_feed,
    record_baseline, session_of, session_start, with_news,
};
use hook_subagent::{subagent_start, subagent_stop};
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};

/// Claude Code's limit for one hook text field (`additionalContext`, `systemMessage`).
pub const HOOK_TEXT_MAX: usize = 10_000;

/// The room the start hooks give the brief, below [`HOOK_TEXT_MAX`].
pub const BRIEF_ROOM: usize = 9_500;

const CAPPED: &[&str] = &["additionalContext", "systemMessage"];

/// The events `mem-harness hook` handles.
pub const EVENTS: &str = "session-start, prompt-submit, pre-tool, post-tool, subagent-start, pre-compact, post-compact, stop or subagent-stop";

/// Cap oversized hook reply text fields at [`HOOK_TEXT_MAX`] UTF-16 units while
/// preserving balanced `<stored-data>` fences.
pub fn fit_reply(reply: String) -> String {
    let over = |v: &Value| {
        v.as_str()
            .is_some_and(|t| mh_core::text::js_len(t) > HOOK_TEXT_MAX)
    };
    let Ok(mut v) = mh_json::parse(&reply) else {
        return reply;
    };
    let fit = |t: &str| {
        mh_core::text::whole_lines_fenced(t, HOOK_TEXT_MAX, &|n| {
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
    if let Some(mut h) = v.get("hookSpecificOutput").cloned() {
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

pub(super) fn output(event: &str, text: &str) -> String {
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

/// What a hook reaches outside itself; tests give their own.
pub struct Deps<'a> {
    pub run: &'a crate::brief::Runner<'a>,
    pub ready: &'a (dyn Fn(&Config, &Path) -> Vec<Readiness> + Sync + 'a),
    pub harness: Option<PathBuf>,
    pub state: PathBuf,
    pub feed: &'a crate::spend::Feed<'a>,
    pub now: u64,
}

/// Handle one hook event and return the one-line JSON for Claude Code's stdout.
pub fn run_hook(cfg: &Config, project: &Path, event: &str, stdin: &str) -> Result<String, String> {
    let harness = mh_core::inbox::harness_dir(project);
    run_hook_with_harness(cfg, project, harness, event, stdin)
}

/// Handle one hook event with an explicit optional harness dir (used when
/// evaluating `pre-tool` fail-closed from `$HOME` with `harness: None`, `MH2-1`).
pub fn run_hook_with_harness(
    cfg: &Config,
    project: &Path,
    harness: Option<PathBuf>,
    event: &str,
    stdin: &str,
) -> Result<String, String> {
    let ready = |c: &Config, p: &Path| crate::ready::check(c, p);
    let deps = Deps {
        run: &crate::run_command,
        ready: &ready,
        harness,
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

/// [`run_hook`] with its outside reach given.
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
        "subagent-start" => subagent_start(cfg, project, stdin, deps, praxis_run),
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
        "subagent-stop" => subagent_stop(cfg, project, stdin, deps, praxis_run),
        other => Err(format!("unknown hook event \"{other}\"; use {EVENTS}")),
    }
}
