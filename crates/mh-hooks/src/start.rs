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
    load_ready_aged(harness, max_age).map(|(list, _)| list)
}

/// [`load_ready`] and how old the check is, in seconds.
pub fn load_ready_aged(harness: &Path, max_age: Duration) -> Option<(Vec<Readiness>, u64)> {
    let text = std::fs::read_to_string(ready_file(harness)).ok()?;
    let v = mh_json::parse(text.trim()).ok()?;
    let at = v.get("at").and_then(Value::as_i64)? as u64;
    let age = now_secs().saturating_sub(at);
    if age > max_age.as_secs() {
        return None;
    }
    let s = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).map(str::to_string);
    let list = v
        .get("backends")?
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
                behind_commits: x.get("behind_commits").and_then(Value::as_i64),
                analysed_at: s(x, "analysed_at"),
                reviewer_tools: Vec::new(),
                groups_off: Vec::new(),
                health: s(x, "health").and_then(|h| mh_core::HealthState::parse(&h)),
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some((list, age))
}

/// `age` seconds as the brief says it: "under a minute", "12 min",
/// "3 h 5 min".
fn age_words(age: u64) -> String {
    let m = age / 60;
    match (m / 60, m % 60) {
        (0, 0) => "under a minute".to_string(),
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// Longest readiness summary or fix the brief shows; a longer one is cut
/// at a sentence or clause end, or left out, naming `harness_status`
/// (which shows it whole).
pub const BRIEF_TEXT: usize = 200;

/// Neutralize prompt-injection sentinels and `<stored-data>` breakout tags
/// inside backend readiness text before rendering into `## Setup`.
fn defang_brief_text(s: &str) -> String {
    mh_core::velum::fence::defang_prompt_sentinels(&mh_core::velum::fence::defang_stored_data(s))
}

/// `r` with its summary and fix as the brief shows them.
fn for_brief(r: &Readiness) -> Readiness {
    let mut r = r.clone();
    let clean_summary = defang_brief_text(&r.summary);
    r.summary = mh_core::text::shown(&clean_summary, BRIEF_TEXT, "harness_status");
    // A call is never cut: one too long is named, not shown.
    if let Some(f) = r.fix.take() {
        let clean_fix = defang_brief_text(&f);
        r.fix = Some(if clean_fix.chars().count() > BRIEF_TEXT {
            "harness_status gives it".to_string()
        } else {
            clean_fix
        });
    }
    r
}

/// True when a readiness summary explicitly promises that the next read/lookup
/// refreshes the map automatically (as opposed to merely reporting "N commits behind").
pub fn self_refreshes(summary: &str) -> bool {
    let low = summary.to_ascii_lowercase();
    low.contains("the next read")
        || low.contains("the next lookup")
        || low.contains("brings it up to date")
        || low.contains("refreshes it")
        || low.contains("refresh on next")
}

/// How far a ready map is behind, from a readiness summary that says so:
/// the `; `-part that says it, without Chisel's commit hashes. Chisel
/// 0.27, Wikifier 5.8 and stele-context 2.7 call a map behind HEAD (or
/// behind edits on disk) `ready`, because their next read brings it up to
/// date, and say how far behind in the summary: `...; analysed at X, HEAD
/// Y, 2 commits behind, the next read call brings it up to date` gives `2
/// commits behind, the next read call brings it up to date`. None when the
/// summary says nothing of the kind.
pub fn catching_up(summary: &str) -> Option<String> {
    // Chisel: "2 commits behind"; Wikifier: "behind the last commit",
    // "3 files (...) changed since the map"; stele-context: "HEAD is now
    // c52b0047: the next lookup refreshes it".
    const SAYS: &[&str] = &[
        "behind",
        "changed since",
        "changed on disk",
        "HEAD is now",
        "the next lookup",
        "the next read",
    ];
    let part = summary
        .split("; ")
        .find(|p| SAYS.iter().any(|w| p.contains(w)))?;
    // Chisel's commits come first ("analysed at X, HEAD Y, 2 commits
    // behind, ..."): the brief keeps the distance, not the hashes.
    let mut tail = part.trim();
    loop {
        let piece = tail.split(", ").next().unwrap_or("");
        let hashes = piece.starts_with("analysed at ")
            || (piece.starts_with("HEAD ") && !piece.starts_with("HEAD is"));
        match tail.split_once(", ") {
            Some((_, rest)) if hashes => tail = rest,
            _ => break,
        }
    }
    let clean_tail = defang_brief_text(tail.trim());
    Some(mh_core::text::shown(
        &clean_tail,
        BRIEF_TEXT,
        "harness_status",
    ))
}

/// Readiness as brief lines: a compact `ready:` list, one line per backend
/// that is not ready or has something to say (a ready map that is behind
/// says how far, in the tool's words; never a call to update it, since the
/// next read does), and one line for the tools too old to answer (with the
/// version to upgrade to). An older tool's `stale` state is shown with its
/// fix, as it gives them: its next read does not catch up.
pub fn ready_lines(cfg: &Config, list: &[Readiness]) -> Vec<String> {
    lines_of(cfg, list, None)
}

/// [`ready_lines`] for a check saved `age` seconds ago (a sub-agent's
/// brief, `harness_brief`, `mem-harness brief`). Field report 2026-12-11
/// (F3): those briefs said "chisel: ready, 2 commits behind" and "stele:
/// ready, HEAD is now e70b47a8" from the session start's check while a
/// commit had moved both. A count or a hash from a saved check is stale
/// as current, so these lines state neither: a map behind HEAD is in the
/// plain `ready:` list, an older tool's `stale` line keeps its fix but not
/// its summary, and one line says how old the check is, that the next read
/// call brings a map behind HEAD up to date, and that `harness_status`
/// asks now. The exact figures stay on the live paths (`harness_status`,
/// `doctor`, the session start that has just asked).
pub fn cached_ready_lines(cfg: &Config, list: &[Readiness], age: u64) -> Vec<String> {
    lines_of(cfg, list, Some(age))
}

/// Whether a `missing` / `empty` readiness answer actually says the tool
/// builds its store or graph on first use (so the brief never promises
/// "builds on first use" for an older tool or one that requires a setup step).
fn promises_first_use_build(r: &Readiness) -> bool {
    let low = r.summary.to_ascii_lowercase();
    let fix = r.fix.as_deref().unwrap_or("").to_ascii_lowercase();
    low.contains("first")
        || low.contains("auto")
        || fix.contains("first")
        || fix.contains("atlas_build")
}

fn lines_of(cfg: &Config, list: &[Readiness], cached: Option<u64>) -> Vec<String> {
    let mut ready = Vec::new();
    let mut first_write = Vec::new();
    let mut old = Vec::new();
    let mut said = Vec::new();
    for (whole, r) in list.iter().zip(list.iter().map(for_brief)) {
        let r = &r;
        let behind_auto = (r.ready == Some(true) && r.state == "ready" && r.fix.is_none())
            .then(|| catching_up(&whole.summary))
            .flatten();
        let behind_no_refresh = r.ready == Some(true) && whole.behind_without_refresh();
        match r.ready {
            Some(true) if behind_no_refresh && cached.is_some() => said.push(format!(
                "- {}: behind ({}){}",
                r.backend,
                if r.state == "stale" {
                    "stale"
                } else {
                    "map behind HEAD"
                },
                r.fix
                    .as_ref()
                    .map(|f| format!("; fix: {f}"))
                    .unwrap_or_default()
            )),
            Some(true) if behind_no_refresh => {
                let mut line = format!(
                    "- {}: {}",
                    r.backend,
                    if r.state == "stale" {
                        "behind (stale)".to_string()
                    } else if let Some(n) = whole.behind_commits.filter(|n| *n > 0) {
                        format!("behind ({n} commits)")
                    } else {
                        "behind".to_string()
                    }
                );
                if !r.summary.is_empty() {
                    line.push_str(&format!(": {}", r.summary));
                }
                if let Some(f) = &r.fix {
                    line.push_str(&format!("; fix: {f}"));
                }
                said.push(line);
            }
            Some(true) if behind_auto.is_some() && cached.is_some() => {
                ready.push(r.backend.clone());
            }
            Some(true) if cached.is_some() && r.state != "ready" && r.state != "missing" => said
                .push(format!(
                    "- {}: ready ({}){}",
                    r.backend,
                    r.state,
                    r.fix
                        .as_ref()
                        .map(|f| format!("; fix: {f}"))
                        .unwrap_or_default()
                )),
            Some(true) if behind_auto.is_some() => said.push(format!(
                "- {}: ready, {}",
                r.backend,
                behind_auto.unwrap_or_default()
            )),
            Some(true) if r.state == "ready" => ready.push(r.backend.clone()),
            // C1 ruling: the first write makes the store; nothing to do.
            Some(true) if r.state == "missing" => first_write.push(r.backend.clone()),
            Some(false)
                if (r.state == "missing" || r.state == "empty")
                    && promises_first_use_build(whole) =>
            {
                said.push(format!(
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
                ))
            }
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
    if let (Some(age), false) = (cached, lines.is_empty()) {
        lines.push(format!(
            "- Readiness as of the session start {} ago: a map behind HEAD is brought up to date by the next read call; harness_status asks now.",
            age_words(age)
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
/// name is not in the backend's disabled set. A tool switched off through
/// its group is seen only by [`tool_on_in`] with the lists the MCP server
/// saved.
pub fn tool_on(cfg: &Config, exposed: &str) -> bool {
    tool_on_in(cfg, None, exposed)
}

/// [`tool_on`], and, when `harness` holds the list the backend's server
/// last gave under the same disable list (`mh_core::offered`), the tool
/// must be in it: a group switched off hides its tools from that list.
pub fn tool_on_in(cfg: &Config, harness: Option<&Path>, exposed: &str) -> bool {
    if exposed.starts_with("harness_") {
        return true;
    }
    cfg.backends.iter().any(|b| {
        let Some(own) = exposed.strip_prefix(&format!("{}_", b.name)) else {
            return false;
        };
        let disabled = cfg.disabled_in(&b.name);
        if disabled.iter().any(|d| d.eq_ignore_ascii_case(own)) {
            return false;
        }
        match harness.and_then(|h| mh_core::offered::load(h, &b.name, &disabled)) {
            Some(listed) => listed.iter().any(|t| t == exposed),
            None => true,
        }
    })
}

/// The role card SubagentStart gives a sub-agent of `agent_type`
/// (`templates.roles`, then words in the type, else the general card), or
/// `None` when the config has no card for it.
///
/// The harness adds its own lines (never from a project file): that the
/// final message is saved to disk (`brief.save_handbacks`), and that a
/// "hand back now" from the harness is to be done at once
/// (`brief.context_check`). No line states a context figure.
pub fn role_card(cfg: &Config, harness: Option<&Path>, agent_type: &str) -> Option<String> {
    role_card_composed(cfg, harness, agent_type, &[], None)
}

/// [`role_card`] composed with optional Relatum `<id>#<slug>` DomainPack IDs
/// and an optional shared Chisel `verification_contract` (Contract 5).
pub fn role_card_composed(
    cfg: &Config,
    harness: Option<&Path>,
    agent_type: &str,
    domain_packs: &[String],
    contract: Option<&mh_core::contract::VerificationContract>,
) -> Option<String> {
    let kind = cfg.templates.role_for(agent_type)?;
    let (text, named) = cfg
        .templates
        .compose_named(
            kind,
            &|t| tool_on_in(cfg, harness, t),
            domain_packs,
            contract,
            cfg.brief.coordinator_non_ic,
        )
        .ok()?;
    if text.trim().is_empty() {
        return None;
    }
    let mut out = format!("## Role card ({kind})\n{text}");
    // A short list (`listed_tools`) may hide a tool the card names.
    if let Some(line) = cfg.unlisted_line(&named) {
        out.push('\n');
        out.push_str(&line);
    }
    if cfg.brief.save_handbacks {
        out.push('\n');
        out.push_str(&crate::handback::card_line());
    }
    if cfg.brief.context_check {
        out.push_str("\nWhen the harness tells you to hand back, do it at once: write your hand-off and hand back, whatever state the work is in.");
    }
    Some(out)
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
    if let Some(tier) = mh_core::HostKind::wrapped_sandbox_tier() {
        let label = if tier.eq_ignore_ascii_case("wrapped") {
            "wrapped via Legatus".to_string()
        } else {
            format!("wrapped ({tier}) via Legatus")
        };
        out.push(format!(
            "- Sandbox: {label} (kernel write-fence active; .git/.sigillum write-locked and credential paths read-denied)."
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(name: &str, ready: Option<bool>, state: &str, summary: &str) -> Readiness {
        let mut rd = Readiness {
            backend: name.into(),
            cli: name.into(),
            ready,
            state: state.into(),
            summary: summary.into(),
            fix: (ready == Some(false)).then(|| format!("{name}_index")),
            version: None,
            behind_commits: None,
            analysed_at: None,
            reviewer_tools: Vec::new(),
            groups_off: Vec::new(),
            health: None,
        };
        rd.health = Some(rd.effective_health());
        rd
    }

    /// Chisel 0.27, Wikifier 5.9 and stele-context 2.7 call a map behind
    /// HEAD `ready` with no fix (their next read catches up) and say how
    /// far behind in the summary (Chisel's and Wikifier's texts from their
    /// release builds, stele-context's from its builder's hand-back). The brief keeps that
    /// short true tail and names no update call; an older Chisel's `stale`
    /// keeps its fix, since its next read does not catch up.
    #[test]
    fn a_map_behind_head_is_ready_with_its_distance_and_no_update_call() {
        let cfg = Config::builtin();
        let mut chisel = r(
            "chisel",
            Some(true),
            "ready",
            "1 code files, 1 code units, 0 test units, 0 test edges, 1 commits; analysed at 25311c8a66, HEAD a38708367b, 2 commits behind, the next read call brings it up to date",
        );
        chisel.fix = None;
        let mut job = r(
            "chisel",
            Some(true),
            "ready",
            "4 code files, 9 code units; update job j-1 is bringing it up to HEAD, answers until then say how far behind they are",
        );
        job.fix = None;
        let mut wiki = r(
            "wikifier",
            Some(true),
            "ready",
            "1 files mapped, 0 edges; behind the last commit, the next lookup refreshes it; documents written; scope: whole tree",
        );
        wiki.fix = None;
        let mut disk = r(
            "wikifier",
            Some(true),
            "ready",
            "40 files mapped, 9 edges; 3 files (2 edited, 1 new) changed since the map, the next lookup refreshes it",
        );
        disk.fix = None;
        let mut current = r(
            "chisel",
            Some(true),
            "ready",
            "1 code files, 3 code units, 0 test units, 0 test edges, 3 commits",
        );
        current.fix = None;
        let mut old = r(
            "chisel",
            Some(true),
            "stale",
            "analysed at 59b79140e6, HEAD is 1a2b3c4d5e",
        );
        old.fix = Some("chisel_update".into());
        let mut stele = r(
            "stele",
            Some(true),
            "ready",
            "1200 documents, 9000 symbols, indexed 3 h ago at commit 4885a5da; HEAD is now c52b0047: the next lookup refreshes it.",
        );
        stele.fix = None;
        let mut lane = r(
            "stele",
            Some(true),
            "ready",
            "Worktree: lookups answer from the main checkout's index (1200 documents, 9000 symbols) plus the files that differ here, re-checked on every call.",
        );
        lane.fix = None;
        let lines = ready_lines(&cfg, &[chisel, job, wiki, disk, current, old, stele, lane]);
        assert_eq!(
            lines,
            [
                "- ready: chisel, stele",
                "- chisel: ready, 2 commits behind, the next read call brings it up to date",
                "- chisel: ready, update job j-1 is bringing it up to HEAD, answers until then say how far behind they are",
                "- wikifier: ready, behind the last commit, the next lookup refreshes it",
                "- wikifier: ready, 3 files (2 edited, 1 new) changed since the map, the next lookup refreshes it",
                "- chisel: behind (stale): analysed at 59b79140e6, HEAD is 1a2b3c4d5e; fix: chisel_update",
                "- stele: ready, HEAD is now c52b0047: the next lookup refreshes it.",
            ]
        );
        for l in lines[1..5].iter().chain(&lines[6..]) {
            assert!(
                !l.contains("update_") && !l.contains("_update") && !l.contains("fix"),
                "{l}"
            );
        }
    }

    /// Field report 2026-12-11 (F3): a brief built from the saved check
    /// states no distance and no commit, and says how old the check is.
    #[test]
    fn a_saved_check_states_no_distance_or_commit_and_says_its_age() {
        let cfg = Config::builtin();
        let mut chisel = r(
            "chisel",
            Some(true),
            "ready",
            "1 code files; analysed at 25311c8a66, HEAD a38708367b, 2 commits behind, the next read call brings it up to date",
        );
        chisel.fix = None;
        let mut stele = r(
            "stele",
            Some(true),
            "ready",
            "12 documents; HEAD is now e70b47a8: the next lookup refreshes it.",
        );
        stele.fix = None;
        let mut old = r(
            "chisel",
            Some(true),
            "stale",
            "analysed at 59b79140e6, HEAD is 1a2b3c4d5e",
        );
        old.fix = Some("chisel_update".into());
        let list = [
            chisel,
            stele,
            old,
            r("trammel", Some(false), "missing", "no plans"),
        ];
        let live = ready_lines(&cfg, &list).join("\n");
        assert!(
            live.contains("2 commits behind") && live.contains("e70b47a8"),
            "{live}"
        );
        let lines = cached_ready_lines(&cfg, &list, 750);
        assert_eq!(
            lines,
            [
                "- ready: chisel, stele",
                "- chisel: behind (stale); fix: chisel_update",
                "- trammel: not ready (missing): no plans; fix: trammel_index",
                "- Readiness as of the session start 12 min ago: a map behind HEAD is brought up to date by the next read call; harness_status asks now.",
            ]
        );
        let all = lines.join("\n");
        for figure in [
            "commits behind",
            "e70b47a8",
            "a38708367b",
            "59b79140e6",
            "HEAD is now",
        ] {
            assert!(!all.contains(figure), "{figure}: {all}");
        }
        assert_eq!(age_words(30), "under a minute");
        assert_eq!(age_words(3 * 3600 + 300), "3 h 5 min");
        assert!(cached_ready_lines(&cfg, &[], 60).is_empty());
    }

    #[test]
    fn ready_ones_are_one_line_and_the_rest_say_why() {
        let cfg = Config::builtin();
        let list = vec![
            r(
                "stele",
                Some(false),
                "empty",
                "0 documents indexed; first lookup builds it",
            ),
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
            "- stele: builds on first use (0 documents indexed; first lookup builds it); to build it now: stele_index"
        );
        assert_eq!(lines[2], "- chisel: behind (stale): 12 files behind");
        assert_eq!(
            lines[3],
            "- probatio: not ready (missing): never analysed; fix: probatio_index"
        );
        assert!(lines[4].starts_with("- Too old to report readiness (upgrade to): trammel 4.6.0."));
        assert_eq!(lines.len(), 5);
        // A long summary is cut at a sentence end in the brief, naming the
        // call that shows it whole; a long fix is named, never cut.
        let mut long = r("chisel", Some(true), "stale", "");
        long.summary = format!("Behind by 12 files. {}", "more words ".repeat(30));
        long.fix = Some(format!("chisel_update {}", "x ".repeat(120)));
        assert_eq!(
            ready_lines(&cfg, &[long])[0],
            "- chisel: behind (stale): Behind by 12 files. (cut; harness_status gives the rest); fix: harness_status gives it"
        );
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
        assert!(load_ready_aged(&dir, READY_MAX_AGE).unwrap().1 < 60);
        let text = std::fs::read_to_string(ready_file(&dir)).unwrap();
        // The stamp as written, not `now_secs()` again: the clock may have
        // passed a second since the save.
        let at = text.find("\"at\":").expect("a stamp") + "\"at\":".len();
        let digits = text[at..].chars().take_while(char::is_ascii_digit).count();
        let old = format!("{}1000{}", &text[..at], &text[at + digits..]);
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
    fn role_cards_state_no_figure_and_skip_tools_that_are_off() {
        let mut cfg = Config::builtin();
        let card = role_card(&cfg, None, "mesh-builder").unwrap();
        assert!(
            card.starts_with("## Role card (builder)\nYou are a BUILDER"),
            "{card}"
        );
        assert!(
            !card.contains("tokens") && !card.contains("300,000"),
            "{card}"
        );
        assert!(card.contains(".swarmwork/handbacks/"), "{card}");
        assert!(
            card.contains("When the harness tells you to hand back"),
            "{card}"
        );
        assert!(
            card.contains("probatio_mutate_patch {worktree_root: <worktree>, faults: ["),
            "{card}"
        );
        cfg.brief.save_handbacks = false;
        assert!(!role_card(&cfg, None, "mesh-builder")
            .unwrap()
            .contains("handbacks"));
        let general = role_card(&cfg, None, "Explore").unwrap();
        assert!(general.starts_with("## Role card (general)"), "{general}");
        assert!(!general.contains("BUILDER"), "{general}");
        assert!(general.len() < 500, "{}", general.len());
        cfg.templates
            .roles
            .insert("Explore".into(), "checker".into());
        assert!(role_card(&cfg, None, "explore")
            .unwrap()
            .contains("CHECKER"));
        cfg.backends.retain(|b| b.name != "probatio");
        let card = role_card(&cfg, None, "builder").unwrap();
        assert!(!card.contains("probatio"), "{card}");
        assert!(tool_on(&cfg, "relatum_get") && tool_on(&cfg, "harness_ask"));
        assert!(!tool_on(&cfg, "probatio_mutate_diff"));
        cfg.templates.texts.clear();
        assert!(role_card(&cfg, None, "builder").is_none());
    }

    /// With a short list (`listed_tools`), a card that names a tool the
    /// list hides ends with one line naming those tools and how to reach
    /// them; the harness's own tools are always listed.
    #[test]
    fn a_card_names_the_tools_the_short_list_hides() {
        let mut cfg = Config::builtin();
        let card = role_card(&cfg, None, "Explore").unwrap();
        assert!(!card.contains("harness_call"), "{card}");
        cfg.listed_tools = Some(vec!["chisel_*".into()]);
        let card = role_card(&cfg, None, "Explore").unwrap();
        assert!(card.contains("chisel_diff_impact") && card.contains("harness_ask"));
        assert!(
            card.contains("Not in your tool list, so run them through harness_call {tool, arguments}: stele_find_references, wikifier_get_dependents."),
            "{card}"
        );
        cfg.listed_tools = Some(vec![
            "chisel_*".into(),
            "stele_*".into(),
            "wikifier_get_dependents".into(),
        ]);
        assert!(!role_card(&cfg, None, "Explore")
            .unwrap()
            .contains("harness_call"));
    }

    /// A tool switched off through its group is not on once the MCP server
    /// saved what the backend listed under the same disable list.
    #[test]
    fn a_tool_off_through_its_group_is_not_on() {
        let cfg = Config::builtin();
        let h = std::env::temp_dir().join(format!("mh-start-offered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        assert!(tool_on_in(&cfg, Some(&h), "stele_impact_radius"));
        let disabled = cfg.disabled_in("stele");
        let listed = vec!["stele_find_references".to_string()];
        mh_core::offered::save(&h, "stele", &disabled, &listed).unwrap();
        assert!(!tool_on_in(&cfg, Some(&h), "stele_impact_radius"));
        assert!(tool_on_in(&cfg, Some(&h), "stele_find_references"));
        assert!(tool_on(&cfg, "stele_impact_radius"));
        // Saved under another disable list: not trusted.
        mh_core::offered::save(&h, "stele", &[], &listed).unwrap();
        assert!(tool_on_in(&cfg, Some(&h), "stele_impact_radius"));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn stale_behind_map_without_refresh_is_never_plain_ready() {
        let cfg = Config::builtin();
        let stale_with_fix = Readiness {
            backend: "atlas".into(),
            cli: "atlas".into(),
            ready: Some(true),
            state: "ready".into(),
            summary: "5 commits behind HEAD".into(),
            fix: Some("atlas_build".into()),
            version: None,
            behind_commits: Some(5),
            analysed_at: None,
            reviewer_tools: Vec::new(),
            groups_off: Vec::new(),
            health: None,
        };
        assert!(stale_with_fix.behind_without_refresh());
        assert!(
            stale_with_fix.line().contains("atlas: behind:"),
            "{}",
            stale_with_fix.line()
        );
        let live = ready_lines(&cfg, std::slice::from_ref(&stale_with_fix)).join("\n");
        assert!(
            live.contains("- atlas: behind (5 commits)") && live.contains("fix: atlas_build"),
            "{live}"
        );
        assert!(!live.contains("- ready: atlas"), "{live}");
        let cached = cached_ready_lines(&cfg, &[stale_with_fix], 120).join("\n");
        assert!(
            cached.contains("- atlas: behind (map behind HEAD)")
                && cached.contains("fix: atlas_build"),
            "{cached}"
        );
        assert!(!cached.contains("- ready: atlas"), "{cached}");

        // Even when behind_commits is None, a behind summary with a fix must not fall through to plain ready:.
        let behind_no_count = Readiness {
            backend: "atlas".into(),
            cli: "atlas".into(),
            ready: Some(true),
            state: "ready".into(),
            summary: "5 commits behind HEAD".into(),
            fix: Some("atlas_build".into()),
            version: None,
            behind_commits: None,
            analysed_at: None,
            reviewer_tools: Vec::new(),
            groups_off: Vec::new(),
            health: None,
        };
        assert!(behind_no_count.behind_without_refresh());
        let live2 = ready_lines(&cfg, &[behind_no_count]).join("\n");
        assert!(
            live2.contains("- atlas: behind") && live2.contains("fix: atlas_build"),
            "{live2}"
        );
        assert!(!live2.contains("- ready: atlas"), "{live2}");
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
