//! CoordinationHub registration, seal lookup, plan section, and open-work
//! section helpers extracted from [`crate::hub`] for modularity.

use super::{first_line, one_line, program, store_flag, too_old};
use crate::brief::Runner;
use crate::run::CmdOut;
use mh_core::Config;
use mh_json::Value;
use std::path::Path;
use std::time::Duration;

fn seals(cfg: &Config, project: &Path, filters: &[&str], run: &Runner) -> Option<Vec<Value>> {
    let program = program(cfg)?;
    let mut args: Vec<String> = vec!["seals".into(), "--json".into()];
    args.extend(filters.iter().map(|s| s.to_string()));
    args.push("--project-root".into());
    args.push(project.to_string_lossy().into_owned());
    args.extend(store_flag(cfg, &program, project));
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
    let out = run(&program, &argv, project, timeout).ok()?;
    if out.code != Some(0) {
        return None;
    }
    let v = mh_json::parse(out.stdout.trim()).ok()?;
    v.get("seals").and_then(Value::as_array).map(|a| a.to_vec())
}

fn seal_time(seal: &Value) -> Option<f64> {
    match seal.get("updated_at")? {
        Value::Num(n) => n.parse().ok(),
        _ => None,
    }
}

/// Whether `agent` owns a `done` seal in the project's hub, updated at or
/// after `since` (unix seconds) when that is known.
pub fn done_seal(
    cfg: &Config,
    project: &Path,
    agent: &str,
    since: Option<u64>,
    run: &Runner,
) -> bool {
    let filters = ["--owner", agent, "--state", "done", "--limit", "20"];
    let Some(list) = seals(cfg, project, &filters, run) else {
        return false;
    };
    list.iter().any(|s| {
        let note = s
            .get("ref")
            .and_then(Value::as_str)
            .is_some_and(|r| r.starts_with("libellus:"));
        let mine = s.get("owner").and_then(Value::as_str) == Some(agent)
            && s.get("state").and_then(Value::as_str) == Some("done")
            && !note;
        let fresh = match since {
            None => true,
            Some(t) => seal_time(s).is_some_and(|at| at >= t as f64),
        };
        mine && fresh
    })
}

/// SessionStart: register `main` with the hub with no parent, so it is a
/// root agent and may set the plan (`plan_set`, `plan_supersede`).
pub fn register_main(cfg: &Config, project: &Path, run: &Runner) -> Option<String> {
    let program = program(cfg)?;
    let root = project.to_string_lossy().into_owned();
    let mut args: Vec<String> = vec![
        "register".into(),
        cfg.main_agent.clone(),
        "--json".into(),
        "--project-root".into(),
        root,
    ];
    args.extend(store_flag(cfg, &program, project));
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let timeout = Duration::from_secs(cfg.brief.command_timeout_s.max(1));
    let problem = |why: String| {
        Some(format!(
            "- hub: {} is not registered as the root agent, so it cannot set the plan: {why}",
            cfg.main_agent
        ))
    };
    let out = match run(&program, &argv, project, timeout) {
        Ok(o) => o,
        Err(e) if e.contains("not found") => return None,
        Err(e) => return problem(one_line(&e, "hub_status")),
    };
    if out.code != Some(0) {
        return problem(first_line(&out));
    }
    let Ok(v) = mh_json::parse(out.stdout.trim()) else {
        return problem(format!(
            "its answer is not JSON: {}",
            one_line(out.stdout.lines().next().unwrap_or(""), "hub_status")
        ));
    };
    if v.get("registered").and_then(Value::as_bool) == Some(false) {
        let reason = v.get("reason").and_then(Value::as_str).unwrap_or("refused");
        if reason == "collision" {
            return None;
        }
        return problem(format!("the hub refused ({reason})"));
    }
    match v.get("parent_id") {
        None | Some(Value::Null) => None,
        Some(p) => problem(format!("it has parent {}", p.to_json())),
    }
}

/// The plan section from `coordinationhub plan --json` (the `plan_get` reply).
pub fn plan_lines(label: &str, res: Result<CmdOut, String>, subagent: bool) -> Option<Vec<String>> {
    let err = |m: String| Some(vec![format!("- {label}: {m}")]);
    let o = match res {
        Err(e) => return err(one_line(&e, "hub_plan_get")),
        Ok(o) => o,
    };
    if too_old(&o, "plan") {
        return None;
    }
    if o.code != Some(0) {
        return err(first_line(&o));
    }
    let v = match mh_json::parse(o.stdout.trim()) {
        Ok(v) if v.as_object().is_some() => v,
        Ok(_) => return err("plan output is not a JSON object".into()),
        Err(e) => return err(format!("plan output is not JSON ({})", e.msg)),
    };
    let text = |x: &Value, k: &str| {
        x.get(k)
            .and_then(Value::as_str)
            .map(|s| crate::brief::neutralise(&one_line(s, "hub_plan_get")))
            .filter(|s| !s.is_empty())
    };
    let objective = text(&v, "objective");
    let next = text(&v, "next_step");
    let areas: Vec<&Value> = v
        .get("superseded")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    if objective.is_none() && next.is_none() && areas.is_empty() {
        return None;
    }
    let mut lines = vec!["## Plan (CoordinationHub)".to_string()];
    lines.push(format!(
        "- Objective: {}",
        objective.as_deref().unwrap_or("(not set)")
    ));
    lines.push(format!(
        "- Next step: {}",
        next.as_deref().unwrap_or("(not set)")
    ));
    for a in &areas {
        let paths: Vec<String> = a
            .get("paths")
            .and_then(Value::as_array)
            .map(|p| {
                p.iter()
                    .filter_map(Value::as_str)
                    .map(|s| format!("`{}`", s.replace('`', "")))
                    .collect()
            })
            .unwrap_or_default();
        lines.push(format!(
            "- Superseded {}: {}; replaced by {} ({}). Paused: do not resume.",
            text(a, "slug").unwrap_or_else(|| "?".into()),
            if paths.is_empty() {
                "no paths".to_string()
            } else {
                paths.join(", ")
            },
            text(a, "replaced_by").unwrap_or_else(|| "?".into()),
            text(a, "reason").unwrap_or_else(|| "no reason given".into()),
        ));
    }
    let stamp = text(&v, "plan_stamp").unwrap_or_else(|| "(none)".into());
    lines.push(format!("- Plan stamp: {stamp}"));
    if subagent {
        lines.push(format!(
            "- Before acting: restate the objective and the superseded areas you must not touch; run hub_plan_get, and if its plan_stamp is not {stamp}, the plan changed after this brief: stop and re-read it."
        ));
    }
    Some(lines)
}

/// How many open seals the "Open work" line names.
pub const OPEN_SHOWN: usize = 5;

const OLDER_UNCHECKED: &str = "; older ones not checked: hub_seal_ls state=open";

/// Which of these open seals' notes are still open where they live.
pub type StillOpen<'a> = dyn Fn(&[String]) -> Vec<bool> + Sync + 'a;

/// The "Open work" section from `coordinationhub seals --json --state open --limit 12`.
pub fn open_work_lines(
    label: &str,
    res: Result<CmdOut, String>,
    still_open: &StillOpen,
) -> Option<Vec<String>> {
    let err = |m: String| Some(vec![format!("- {label}: {m}")]);
    let o = match res {
        Err(e) => return err(one_line(&e, "hub_seal_ls")),
        Ok(o) => o,
    };
    if too_old(&o, "seals") {
        return None;
    }
    if o.code != Some(0) {
        return err(first_line(&o));
    }
    let v = match mh_json::parse(o.stdout.trim()) {
        Ok(v) => v,
        Err(e) => return err(format!("seals output is not JSON ({})", e.msg)),
    };
    let Some(list) = v.get("seals").and_then(Value::as_array) else {
        return err("seals output has no seals list".into());
    };
    let open: Vec<&Value> = list
        .iter()
        .filter(|s| s.get("state").and_then(Value::as_str).unwrap_or("open") == "open")
        .collect();
    let refs: Vec<String> = open
        .iter()
        .map(|s| {
            s.get("ref")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        })
        .collect();
    let keep = still_open(&refs);
    let open: Vec<&Value> = open
        .into_iter()
        .zip(keep.into_iter().chain(std::iter::repeat(true)))
        .filter(|(_, k)| *k)
        .map(|(s, _)| s)
        .collect();
    let more = v.get("more").and_then(Value::as_bool) == Some(true);
    if open.is_empty() {
        return (more && !refs.is_empty()).then(|| {
            vec![
                "## Open work (CoordinationHub)".to_string(),
                format!(
                    "- Open work: none of the {} newest open seals is still open in its tool{OLDER_UNCHECKED}",
                    refs.len()
                ),
            ]
        });
    }
    let text = |x: &Value, k: &str| {
        x.get(k)
            .and_then(Value::as_str)
            .map(|s| crate::brief::neutralise(&one_line(s, "hub_seal_ls")))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "?".into())
    };
    let shown: Vec<String> = open
        .iter()
        .take(OPEN_SHOWN)
        .map(|s| {
            format!(
                "`{}` ({})",
                text(s, "ref").replace('`', ""),
                text(s, "owner")
            )
        })
        .collect();
    let rest = if open.len() > OPEN_SHOWN { ", ..." } else { "" };
    let unchecked = if more { OLDER_UNCHECKED } else { "" };
    Some(vec![
        "## Open work (CoordinationHub)".to_string(),
        format!(
            "- Open work: {} open ({}{rest}){unchecked}",
            open.len(),
            shown.join(", ")
        ),
    ])
}
