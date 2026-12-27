//! Concurrent brief section execution, setup summary, and composition
//! extracted from [`crate::brief`] (`MH2-11`).

use super::brief_parsers::{
    claims_lines, libellus_lines, one_line, rules_lines, text_section_lines, MAX_ERROR,
};
use super::{assemble, libellus_head, Section};
use crate::run::{run_command, CmdOut};
use crate::stores::State;
use mh_core::config::SectionSpec;
use mh_core::Config;
use mh_json::Value;
use std::path::Path;
use std::time::Duration;

pub(super) const CHISEL_HEADING: &str = "## Open test issues";
const NEWS_HEADING: &str = "## Since last session";

fn label(spec: &SectionSpec) -> String {
    Path::new(&spec.command)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&spec.name)
        .to_string()
}

fn cfg_store<'a>(stores: &'a [mh_core::StoreSpec], tool: &str) -> Option<&'a mh_core::StoreSpec> {
    stores.iter().find(|st| st.tool == tool)
}

fn run_section(
    spec: &SectionSpec,
    cfg: &Config,
    project: &Path,
    agent: &str,
    timeout: Duration,
    run: &Runner,
) -> Option<Vec<String>> {
    if !spec.only_if_exists.is_empty() && !project.join(&spec.only_if_exists).exists() {
        return None;
    }
    if !spec.only_if_store.is_empty()
        && !cfg
            .storage_dir(&spec.only_if_store, project)
            .is_some_and(|d| d.is_dir())
    {
        return None;
    }
    let stores = cfg.stores.as_slice();
    if spec.parse == "relatum-rules" {
        let store = match cfg_store(stores, "relatum") {
            Some(st) => crate::stores::locate(project, st).ok().flatten()?,
            None => mh_adapters::relatum::store_dir(project)?,
        };
        return rules_lines(Some(mh_adapters::relatum::active_rules(&store)));
    }
    let mut args: Vec<String> = spec
        .args
        .iter()
        .map(|a| a.replace("{agent}", agent))
        .collect();
    if matches!(spec.parse.as_str(), "hub-plan" | "hub-open-work") {
        args.extend(crate::hub::store_flag(cfg, &spec.command, project));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let res = run(&spec.command, &args, project, timeout);
    match spec.parse.as_str() {
        "libellus" => libellus_lines(&label(spec), &spec.tool, res),
        "adsertio-claims" => claims_lines(&label(spec), res),
        "chisel-issues" => text_section_lines(&label(spec), &spec.tool, CHISEL_HEADING, res),
        "hub-plan" => crate::hub::plan_lines(&label(spec), res, agent != cfg.main_agent),
        "hub-open-work" => {
            let check = |refs: &[String]| still_open(cfg, project, timeout, run, refs);
            crate::hub::open_work_lines(&label(spec), res, &check)
        }
        "text" => text_section_lines(&spec.name, &spec.tool, &spec.heading, res),
        other => Some(vec![format!("- {}: unknown parse {other:?}", spec.name)]),
    }
}

fn still_open(
    cfg: &Config,
    project: &Path,
    timeout: Duration,
    run: &Runner,
    refs: &[String],
) -> Vec<bool> {
    let relatum = || match cfg_store(&cfg.stores, "relatum") {
        Some(st) => crate::stores::locate(project, st).ok().flatten(),
        None => mh_adapters::relatum::store_dir(project),
    };
    std::thread::scope(|s| {
        let handles: Vec<_> = refs
            .iter()
            .map(|r| {
                s.spawn(move || {
                    if let Some(rest) = r.strip_prefix("libellus:") {
                        let Some((agent, id)) = rest.split_once('/') else {
                            return true;
                        };
                        let args = ["get", "--agent", agent, "--id", id];
                        let Ok(o) = run("libellus", &args, project, timeout) else {
                            return true;
                        };
                        let Ok(v) = mh_json::parse(o.stdout.trim()) else {
                            return true;
                        };
                        if o.code != Some(0) {
                            return true;
                        }
                        let closed = v.get("superseded").and_then(Value::as_bool) == Some(true)
                            || v.get("status")
                                .and_then(Value::as_str)
                                .is_some_and(|s| s != "open");
                        return !closed;
                    }
                    if let Some(id) = r.strip_prefix("relatum:") {
                        let Some(store) = relatum() else {
                            return true;
                        };
                        return match mh_adapters::relatum::read_note(&store, id) {
                            Ok(Some(n)) => n.status != "superseded" && n.superseded_by.is_none(),
                            _ => true,
                        };
                    }
                    true
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(true))
            .collect()
    })
}

fn setup_section(
    cfg: &Config,
    project: &Path,
    ready: Option<&[crate::ready::Readiness]>,
    ready_age: Option<u64>,
    more: &[String],
) -> Option<Section> {
    let mut absent = Vec::new();
    let mut lines = vec!["## Setup".to_string()];
    let mut refused = Vec::new();
    let self_made = ready
        .map(crate::start::made_on_first_write)
        .unwrap_or_default();
    for (tool, state) in crate::stores::missing(&cfg.stores, project) {
        match state {
            State::Refused(why) => refused.push(format!(
                "- {tool}: {}",
                one_line(&why, MAX_ERROR, "harness_status")
            )),
            _ if self_made.contains(&tool) => {}
            _ => absent.push(tool),
        }
    }
    if let Some(list) = ready {
        lines.extend(match ready_age {
            Some(age) => crate::start::cached_ready_lines(cfg, list, age),
            None => crate::start::ready_lines(cfg, list),
        });
    }
    if !absent.is_empty() {
        lines.push(match ready {
            Some(_) => format!(
                "- Not created yet here: {}. Call harness_init once before writing notes or claims.",
                absent.join(", ")
            ),
            None => format!(
                "- No store yet here for {}: the first note, rule or claim makes it (if that call fails for want of a store, call harness_init once).",
                absent.join(", ")
            ),
        });
    }
    lines.extend(refused);
    // C2-CB-2: surface damaged `.sigillum/spec-lock.manifest` in default text
    // `compose_brief` (without duplicating if `more` already carries it),
    // sanitizing untrusted error text against 14-tag prompt sentinels and
    // `<stored-data>` breakouts.
    let sl = crate::protect::spec_lock::summary(project);
    if sl.damaged && !more.iter().any(|l| l.contains("Spec-Lock ERROR")) {
        let raw_err = sl
            .error
            .as_deref()
            .unwrap_or("corrupt `.sigillum/spec-lock.manifest`");
        let safe_err = one_line(raw_err, MAX_ERROR, "harness_status");
        lines.push(format!("- Spec-Lock ERROR (damaged): {safe_err}"));
    }
    lines.extend(more.iter().cloned());
    lines.extend(crate::start::place_lines(cfg));
    lines.extend(crate::protect::lines(cfg));
    if lines.len() == 1 {
        return None;
    }
    Some(Section::new(5, "harness_status", lines))
}

fn standing_fault_lines(project: &Path) -> Vec<String> {
    mh_core::inbox::harness_dir(project)
        .and_then(|h| mh_core::faults::load(&h))
        .map(|f| {
            mh_core::faults::brief_lines(&f)
                .into_iter()
                .map(|l| one_line(&l, 400, "harness_status"))
                .collect()
        })
        .unwrap_or_default()
}

/// Runs a command for a brief section: (program, args, working directory, time limit).
pub type Runner<'a> = dyn Fn(&str, &[&str], &Path, Duration) -> Result<CmdOut, String> + Sync + 'a;

/// Build the brief with an injectable command runner (for tests).
pub fn compose_brief_with(cfg: &Config, project: &Path, agent: &str, run: &Runner) -> String {
    compose_brief_extras(cfg, project, agent, run, &Extras::default())
}

/// A readiness check to run beside the sections.
pub type ReadyFn<'a> = dyn Fn() -> Vec<crate::ready::Readiness> + Sync + 'a;

/// Work run beside the sections; returns lines for the Setup section.
pub type SetupFn<'a> = dyn Fn() -> Vec<String> + Sync + 'a;

/// What a brief may add beyond its configured sections.
#[derive(Default)]
pub struct Extras<'a> {
    pub ready: Option<&'a ReadyFn<'a>>,
    pub ready_age: Option<u64>,
    pub news: Vec<String>,
    pub setup: Option<&'a SetupFn<'a>>,
    pub max_chars: Option<usize>,
}

/// [`compose_brief_with`] plus readiness and news.
pub fn compose_brief_extras(
    cfg: &Config,
    project: &Path,
    agent: &str,
    run: &Runner,
    extras: &Extras,
) -> String {
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
    let mut ready = None;
    let mut more = Vec::new();
    let mut drift = None;
    let built: Vec<Option<Section>> = std::thread::scope(|s| {
        let check = extras.ready.map(|f| s.spawn(f));
        let setup = extras.setup.map(|f| s.spawn(f));
        let drifted =
            (agent == cfg.main_agent).then(|| s.spawn(|| crate::drift::line(cfg, project)));
        let handles: Vec<_> = cfg
            .brief_sections
            .iter()
            .map(|spec| {
                (
                    spec,
                    s.spawn(move || run_section(spec, cfg, project, agent, timeout, run)),
                )
            })
            .collect();
        let out = handles
            .into_iter()
            .map(|(spec, h)| {
                let lines = h
                    .join()
                    .unwrap_or_else(|_| Some(vec![format!("- {}: section panicked", spec.name)]))?;
                let head = match spec.parse.as_str() {
                    "libellus" => libellus_head(&lines),
                    _ => 1,
                };
                let facts = matches!(spec.parse.as_str(), "relatum-rules" | "adsertio-claims")
                    && lines.first().is_some_and(|l| l.starts_with("## "));
                // Fence ALL external/stored CLI sections (including chisel-issues,
                // text, and failing CLI stderr lines) via Velum `<stored-data>` (`MH2-11`).
                let fenced = matches!(
                    spec.parse.as_str(),
                    "libellus"
                        | "relatum-rules"
                        | "adsertio-claims"
                        | "hub-plan"
                        | "hub-open-work"
                        | "chisel-issues"
                        | "text"
                );
                Some(
                    Section::new(spec.weight, &spec.tool, lines)
                        .with_head(head)
                        .with_facts(facts)
                        .with_fenced(fenced),
                )
            })
            .collect();
        ready = check.and_then(|h| h.join().ok());
        more = setup.and_then(|h| h.join().ok()).unwrap_or_default();
        drift = drifted.and_then(|h| h.join().ok()).flatten();
        out
    });
    more.extend(drift);
    if agent == cfg.main_agent {
        more.extend(standing_fault_lines(project));
        let harness = mh_core::inbox::harness_dir(project);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let gctx = crate::verdict::Ctx {
            project,
            harness: harness.as_deref(),
            run,
            now,
        };
        more.extend(crate::verdict::brief_lines(&gctx));
    }
    let mut sections: Vec<Section> = Vec::new();
    sections.extend(setup_section(
        cfg,
        project,
        ready.as_deref(),
        extras.ready_age,
        &more,
    ));
    if !extras.news.is_empty() {
        let mut lines = vec![NEWS_HEADING.to_string()];
        lines.extend(extras.news.iter().cloned());
        sections.push(Section::new(30, "harness_status", lines));
    }
    sections.extend(built.into_iter().flatten());
    let budget = extras
        .max_chars
        .map_or(cfg.brief.budget_chars, |m| m.min(cfg.brief.budget_chars));
    assemble(agent, &sections, budget)
}

/// Build the brief by running the real tools in `project`, with the
/// readiness the last session start saved (when it is recent).
pub fn compose_brief(cfg: &Config, project: &Path, agent: &str) -> String {
    let saved = mh_core::inbox::harness_dir(project)
        .and_then(|h| crate::start::load_ready_aged(&h, crate::start::READY_MAX_AGE));
    let f = || saved.clone().map(|(l, _)| l).unwrap_or_default();
    let extras = Extras {
        ready: saved.as_ref().map(|_| &f as &ReadyFn),
        ready_age: saved.as_ref().map(|(_, age)| *age),
        ..Extras::default()
    };
    compose_brief_extras(cfg, project, agent, &run_command, &extras)
}
