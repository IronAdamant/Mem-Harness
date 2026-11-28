//! What the harness itself tells an agent: which backends can answer now
//! (readiness, contract C1), jobs that ended while nobody asked, and how
//! much each backend was used last session. Each is a line or two of the
//! brief; the brief has a size budget.

use crate::ready::Readiness;
use mh_core::{usage, Config};
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How old a saved readiness check may be for a sub-agent's brief.
pub const READY_MAX_AGE: Duration = Duration::from_secs(6 * 3600);

/// The file the last readiness check is kept in, inside the harness folder.
pub fn ready_file(harness: &Path) -> PathBuf {
    harness.join("ready.json")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Keep a readiness check for the briefs that do not run one (a
/// sub-agent's, `harness_brief`). Errors are ignored: without it those
/// briefs say less.
pub fn save_ready(harness: &Path, list: &[Readiness]) {
    let items: Vec<Value> = list
        .iter()
        .map(|r| {
            let mut v = r.to_value();
            v.set("backend", Value::str(r.backend.clone()));
            v.set("cli", Value::str(r.cli.clone()));
            v
        })
        .collect();
    let v = Value::obj(vec![
        ("at", Value::Num(now_secs().to_string())),
        ("backends", Value::Array(items)),
    ]);
    if std::fs::create_dir_all(harness).is_ok() {
        // Written in place (no rename: a scanner holding a fresh file makes
        // a rename fail on Windows); a half-written file does not parse.
        let _ = std::fs::write(ready_file(harness), v.to_json() + "\n");
    }
}

/// The saved readiness check, when it is younger than `max_age`.
pub fn load_ready(harness: &Path, max_age: Duration) -> Option<Vec<Readiness>> {
    let text = std::fs::read_to_string(ready_file(harness)).ok()?;
    let v = mh_json::parse(text.trim()).ok()?;
    let at = v.get("at").and_then(Value::as_i64)? as u64;
    if now_secs().saturating_sub(at) > max_age.as_secs() {
        return None;
    }
    let s = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).map(str::to_string);
    v.get("backends")?
        .as_array()?
        .iter()
        .map(|x| {
            Some(Readiness {
                backend: s(x, "backend")?,
                cli: s(x, "cli").unwrap_or_default(),
                ready: x.get("ready").and_then(Value::as_bool),
                state: s(x, "state").unwrap_or_else(|| "unknown".into()),
                summary: s(x, "summary").unwrap_or_default(),
                fix: s(x, "fix"),
                version: s(x, "version"),
            })
        })
        .collect()
}

/// Readiness as brief lines: a compact `ready:` list, one line per backend
/// that is not ready or has something to say, and one line for the tools
/// too old to answer (with the version to upgrade to).
pub fn ready_lines(cfg: &Config, list: &[Readiness]) -> Vec<String> {
    let mut ready = Vec::new();
    let mut first_write = Vec::new();
    let mut old = Vec::new();
    let mut said = Vec::new();
    for r in list {
        match r.ready {
            Some(true) if r.state == "ready" => ready.push(r.backend.clone()),
            // C1 ruling: the first write makes the store; nothing to do.
            Some(true) if r.state == "missing" => first_write.push(r.backend.clone()),
            // Never built, and the first call builds it (Chisel 0.26): not a fault.
            // Stele, Wikifier and Chisel build an empty or missing index on
            // their first call (C5).
            Some(false) if r.state == "missing" || r.state == "empty" => said.push(format!(
                "- {}: builds on first use{}{}",
                r.backend,
                if r.summary.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", r.summary)
                },
                r.fix
                    .as_ref()
                    .map(|f| format!("; to build it now: {f}"))
                    .unwrap_or_default()
            )),
            None if r.summary.starts_with("unknown: upgrade ") => {
                let since = cfg
                    .backends
                    .iter()
                    .find(|b| b.name == r.backend)
                    .and_then(|b| b.ready.as_ref())
                    .map(|s| s.since.clone())
                    .filter(|s| !s.is_empty());
                old.push(match since {
                    Some(v) => format!("{} {v}", r.backend),
                    None => r.backend.clone(),
                });
            }
            _ => said.push(format!("- {}", r.line())),
        }
    }
    let mut lines = Vec::new();
    let mut head = Vec::new();
    if !ready.is_empty() {
        head.push(format!("ready: {}", ready.join(", ")));
    }
    if !first_write.is_empty() {
        head.push(format!(
            "ready, store made by the first write: {}",
            first_write.join(", ")
        ));
    }
    if !head.is_empty() {
        lines.push(format!("- {}", head.join("; ")));
    }
    lines.extend(said);
    if !old.is_empty() {
        lines.push(format!(
            "- Too old to report readiness (upgrade to): {}. Their answers may be empty because nothing is built; harness_status shows more.",
            old.join(", ")
        ));
    }
    lines
}

/// Backends whose readiness says the first write makes their store.
pub fn made_on_first_write(list: &[Readiness]) -> Vec<&str> {
    list.iter()
        .filter(|r| r.ready == Some(true))
        .map(|r| r.backend.as_str())
        .collect()
}

/// `last session (all agents): not called: probatio, adsertio; stele 41, chisel 3`.
/// MCP does not say which agent made a call, so it is per session.
pub fn usage_line(s: &usage::Session) -> Option<String> {
    let mut list: Vec<&usage::BackendUse> =
        s.backends.iter().filter(|b| b.name != "harness").collect();
    if list.is_empty() {
        return None;
    }
    list.sort_by(|a, b| b.calls.cmp(&a.calls).then_with(|| a.name.cmp(&b.name)));
    let unused: Vec<&str> = list
        .iter()
        .filter(|b| b.calls == 0)
        .map(|b| b.name.as_str())
        .collect();
    let used: Vec<String> = list
        .iter()
        .filter(|b| b.calls > 0)
        .map(|b| format!("{} {}", b.name, b.calls))
        .collect();
    let mut parts = Vec::new();
    if !unused.is_empty() {
        parts.push(format!("0 calls: {}", unused.join(", ")));
    }
    if !used.is_empty() {
        parts.push(used.join(", "));
    }
    Some(format!(
        "- Last session's calls (all agents together): {}",
        parts.join("; ")
    ))
}

/// Whether an exposed tool name is on, as far as the hook can tell without
/// the servers' tool lists: its backend is configured and the tool's own
/// name is not in the backend's disabled set. (A tool switched off by its
/// group is not seen here; `harness_template` checks the live catalog.)
pub fn tool_on(cfg: &Config, exposed: &str) -> bool {
    if exposed.starts_with("harness_") {
        return true;
    }
    cfg.backends.iter().any(|b| {
        exposed
            .strip_prefix(&format!("{}_", b.name))
            .is_some_and(|own| {
                !cfg.disabled_in(&b.name)
                    .iter()
                    .any(|d| d.eq_ignore_ascii_case(own))
            })
    })
}

/// The role card SubagentStart gives a sub-agent of `agent_type`
/// (`templates.roles`, then words in the type, else the general card), or
/// `None` when the config has no card for it.
pub fn role_card(cfg: &Config, agent_type: &str) -> Option<String> {
    let kind = cfg.templates.role_for(agent_type)?;
    let text = cfg.templates.fill(kind, &|t| tool_on(cfg, t)).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    Some(format!("## Role card ({kind})\n{text}"))
}

/// Lines every brief carries about where things go: the scratch folder
/// beside the notes store, and when the hub's locks matter.
pub fn place_lines(cfg: &Config) -> Vec<String> {
    let on = |name: &str| cfg.backends.iter().any(|b| b.name == name);
    let mut out = Vec::new();
    if on("relatum") {
        out.push("- Working files (briefs, reports, run output) go in `.swarmwork/`, never in `.swarmnotes/` (only notes go there).".to_string());
    }
    if on("hub") && !cfg.disabled_in("hub").iter().any(|g| g == "locks") {
        out.push("- Hub locks matter when several agents share one working tree; with a worktree each, skip them.".to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &str, ready: Option<bool>, state: &str, summary: &str) -> Readiness {
        Readiness {
            backend: name.into(),
            cli: name.into(),
            ready,
            state: state.into(),
            summary: summary.into(),
            fix: (ready == Some(false)).then(|| format!("{name}_index")),
            version: None,
        }
    }

    #[test]
    fn ready_ones_are_one_line_and_the_rest_say_why() {
        let cfg = Config::builtin();
        let list = vec![
            r("stele", Some(false), "empty", "0 documents indexed"),
            r("wikifier", Some(true), "ready", "40 files"),
            r("hub", Some(true), "ready", "2 agents"),
            r(
                "libellus",
                Some(true),
                "missing",
                "no store; the first write creates it",
            ),
            r(
                "trammel",
                None,
                "unknown",
                "unknown: upgrade trammel to 4.6.0 or later",
            ),
            r("chisel", Some(true), "stale", "12 files behind"),
            r("probatio", Some(false), "missing", "never analysed"),
        ];
        let lines = ready_lines(&cfg, &list);
        assert_eq!(
            lines[0],
            "- ready: wikifier, hub; ready, store made by the first write: libellus"
        );
        assert_eq!(
            lines[1],
            "- stele: builds on first use (0 documents indexed); to build it now: stele_index"
        );
        assert_eq!(lines[2], "- chisel: ready (stale): 12 files behind");
        assert_eq!(
            lines[3],
            "- probatio: builds on first use (never analysed); to build it now: probatio_index"
        );
        assert!(lines[4].starts_with("- Too old to report readiness (upgrade to): trammel 4.6.0."));
        assert_eq!(lines.len(), 5);
        assert_eq!(
            made_on_first_write(&list),
            ["wikifier", "hub", "libellus", "chisel"]
        );
    }

    #[test]
    fn readiness_survives_the_cache_and_expires() {
        let dir = std::env::temp_dir().join(format!("mh-ready-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let list = vec![
            r("stele", Some(false), "empty", "0 documents"),
            r(
                "trammel",
                None,
                "unknown",
                "unknown: upgrade trammel to 4.6.0 or later",
            ),
        ];
        save_ready(&dir, &list);
        assert_eq!(load_ready(&dir, READY_MAX_AGE).unwrap(), list);
        let text = std::fs::read_to_string(ready_file(&dir)).unwrap();
        let old = text.replacen(&format!("\"at\":{}", now_secs()), "\"at\":1000", 1);
        std::fs::write(ready_file(&dir), old).unwrap();
        assert!(load_ready(&dir, READY_MAX_AGE).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unused_backends_are_named_plainly() {
        let s = usage::Session {
            backends: [
                "stele:41",
                "probatio:0",
                "harness:9",
                "adsertio:0",
                "chisel:3",
            ]
            .iter()
            .map(|x| {
                let (n, c) = x.split_once(':').unwrap();
                usage::BackendUse {
                    name: n.into(),
                    calls: c.parse().unwrap(),
                    ..Default::default()
                }
            })
            .collect(),
            ..Default::default()
        };
        assert_eq!(
            usage_line(&s).unwrap(),
            "- Last session's calls (all agents together): 0 calls: adsertio, probatio; stele 41, chisel 3"
        );
    }

    #[test]
    fn role_cards_state_the_figures_and_skip_tools_that_are_off() {
        let mut cfg = Config::builtin();
        let card = role_card(&cfg, "mesh-builder").unwrap();
        assert!(
            card.starts_with("## Role card (builder)\nYou are a BUILDER"),
            "{card}"
        );
        assert!(
            card.contains("plan to end by 300,000 tokens; hand back at 350,000"),
            "{card}"
        );
        assert!(
            card.contains("The harness tells you when you pass each."),
            "{card}"
        );
        let general = role_card(&cfg, "Explore").unwrap();
        assert!(general.starts_with("## Role card (general)"), "{general}");
        assert!(!general.contains("BUILDER"), "{general}");
        assert!(general.len() < 500, "{}", general.len());
        cfg.templates
            .roles
            .insert("Explore".into(), "checker".into());
        assert!(role_card(&cfg, "explore").unwrap().contains("CHECKER"));
        cfg.backends.retain(|b| b.name != "probatio");
        let card = role_card(&cfg, "builder").unwrap();
        assert!(!card.contains("probatio"), "{card}");
        assert!(tool_on(&cfg, "relatum_get") && tool_on(&cfg, "harness_ask"));
        assert!(!tool_on(&cfg, "probatio_mutate_diff"));
        cfg.templates.texts.clear();
        assert!(role_card(&cfg, "builder").is_none());
    }

    #[test]
    fn place_lines_follow_the_configured_backends() {
        let mut cfg = Config::builtin();
        let lines = place_lines(&cfg);
        assert!(lines[0].contains("`.swarmwork/`") && lines[0].contains("never in `.swarmnotes/`"));
        assert!(lines[1].contains("several agents share one working tree"));
        cfg.backends
            .retain(|b| b.name != "hub" && b.name != "relatum");
        assert!(place_lines(&cfg).is_empty());
    }
}
