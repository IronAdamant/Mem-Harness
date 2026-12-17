//! Sub-agents that have gone quiet: started, not stopped, and no tool call
//! for `brief.quiet_minutes`.
//!
//! An agent that never stops to wait is invisible to its lead until it is
//! done, so one stuck on a wait that cannot end looks the same as one at
//! work. The hooks see every tool call of every agent (PostToolUse fires
//! inside sub-agents with `agent_id`), so a call is the agent's heartbeat
//! and the cost is one small file write.
//!
//! Files, under `<state>/agents/<session>/` (names cleaned to
//! `[A-Za-z0-9_-]`, written in place, never renamed):
//! - `<agent>.seen`: `1\t<last seen, Unix seconds>\t<type>\t<name>\t<agent id>`,
//!   written at SubagentStart and at each of the agent's tool calls,
//!   removed at SubagentStop; at a stop to wait on its own background
//!   work ([`waiting`]) it is written again with the stop's time, so the
//!   quiet spell counts from the stop. A call from an agent with no record
//!   (one resumed after it stopped) makes one.
//! - `<agent>.wait`: the ids of the background tasks it stopped to wait
//!   on, space-separated; removed at its next call. An agent waiting on
//!   work that Vigil shows still running is not quiet; one waiting on work
//!   that has ended, or that nothing can see, is told like any other.
//! - `<agent>.told`: `<level> <last seen>`: what the main agent was told
//!   about this quiet spell (1 at the figure, 2 at three times it). A told
//!   file whose last-seen time is not the record's belongs to an older
//!   spell and counts as nothing told.
//! - `.check`: when the session was last checked; the check runs at most
//!   every [`CHECK_EVERY`] seconds.
//! - `.decision-note`: not this module's: the main agent's note for its
//!   next prompt ([`crate::memory::NOTE_FILE`]), kept in the same folder.

use mh_core::identity::subagent_name;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The check runs at most this often (seconds); other calls read one stamp.
pub const CHECK_EVERY: u64 = 180;
/// Session folders with nothing newer than this are removed.
pub const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

fn clean(s: &str) -> String {
    s.chars()
        .take(100)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A field of the record: no tabs, newlines or other control characters.
fn plain(s: &str) -> String {
    s.chars()
        .take(100)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// The folder of one session's sub-agent records.
pub fn session_dir(state: &Path, session: &str) -> PathBuf {
    state.join("agents").join(clean(session))
}

/// Record that sub-agent `id` of `kind` was seen at `now`.
pub fn seen(state: &Path, session: &str, id: &str, kind: &str, now: u64) {
    let (session, id) = (session.trim(), id.trim());
    if session.is_empty() || id.is_empty() {
        return;
    }
    let dir = session_dir(state, session);
    let file = dir.join(format!("{}.seen", clean(id)));
    // A call ends a wait: the agent was woken.
    let _ = std::fs::remove_file(dir.join(format!("{}.wait", clean(id))));
    let text = format!(
        "1\t{now}\t{}\t{}\t{}\n",
        plain(kind),
        plain(&subagent_name(kind, id)),
        plain(id)
    );
    if std::fs::write(&file, &text).is_err() && std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(&file, &text);
    }
}

/// Record when sub-agent `id` started (`<id>.start`, unix seconds), once:
/// a later start of the same id keeps the first time.
pub fn started(state: &Path, session: &str, id: &str, now: u64) {
    let (session, id) = (session.trim(), id.trim());
    if session.is_empty() || id.is_empty() {
        return;
    }
    let dir = session_dir(state, session);
    let file = dir.join(format!("{}.start", clean(id)));
    if file.exists() {
        return;
    }
    if std::fs::write(&file, format!("{now}\n")).is_err() && std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(&file, format!("{now}\n"));
    }
}

/// When sub-agent `id` started, if [`started`] recorded it.
pub fn start_of(state: &Path, session: &str, id: &str) -> Option<u64> {
    let (session, id) = (session.trim(), id.trim());
    if session.is_empty() || id.is_empty() {
        return None;
    }
    let file = session_dir(state, session).join(format!("{}.start", clean(id)));
    std::fs::read_to_string(file).ok()?.trim().parse().ok()
}

/// A sub-agent of `kind` stopped at `now` to wait on its own background
/// `tasks`: its quiet spell starts at the stop, and [`check`] tells of it
/// only when that work is not seen running (the field's case: an agent
/// that ended its turn to wait and was never woken). Its start time is
/// kept for its final stop.
pub fn waiting(state: &Path, session: &str, id: &str, kind: &str, tasks: &[String], now: u64) {
    let (session, id) = (session.trim(), id.trim());
    if session.is_empty() || id.is_empty() {
        return;
    }
    let dir = session_dir(state, session);
    // The stop's input may not name the type: keep the one its calls gave.
    let kept = std::fs::read_to_string(dir.join(format!("{}.seen", clean(id))))
        .ok()
        .and_then(|t| parse_seen(&t))
        .map(|r| r.kind);
    let kind = match kept {
        Some(k) if kind.trim().is_empty() => k,
        _ => kind.to_string(),
    };
    seen(state, session, id, &kind, now);
    let _ = std::fs::remove_file(dir.join(format!("{}.told", clean(id))));
    let ids: Vec<String> = tasks.iter().map(|t| clean(t)).collect();
    let _ = std::fs::write(dir.join(format!("{}.wait", clean(id))), ids.join(" "));
}

/// Sub-agent `id` stopped: forget it.
pub fn gone(state: &Path, session: &str, id: &str) {
    if session.trim().is_empty() || id.trim().is_empty() {
        return;
    }
    let dir = session_dir(state, session.trim());
    for ext in ["seen", "told", "start", "wait", "paused"] {
        let _ = std::fs::remove_file(dir.join(format!("{}.{ext}", clean(id.trim()))));
    }
}

/// Sub-agent `id` is no longer at work: its result was delivered (its
/// `SubagentHandback` call, after which the host sends no stop) or its
/// lead stopped it. It leaves the quiet list; its start time stays for a
/// stop that may still come.
pub fn left(state: &Path, session: &str, id: &str) {
    if session.trim().is_empty() || id.trim().is_empty() {
        return;
    }
    let dir = session_dir(state, session.trim());
    for ext in ["seen", "told", "wait"] {
        let _ = std::fs::remove_file(dir.join(format!("{}.{ext}", clean(id.trim()))));
    }
}

/// Whether `id` is a sub-agent this session's hooks have seen, and its
/// record when there is one (a type-less record otherwise).
pub fn known(state: &Path, session: &str, id: &str) -> Option<Seen> {
    let (session, id) = (session.trim(), id.trim());
    if session.is_empty() || id.is_empty() {
        return None;
    }
    let dir = session_dir(state, session);
    let base = clean(id);
    if let Some(rec) = std::fs::read_to_string(dir.join(format!("{base}.seen")))
        .ok()
        .and_then(|t| parse_seen(&t))
    {
        return Some(rec);
    }
    ["start", "wait", "paused", "handback"]
        .iter()
        .any(|ext| dir.join(format!("{base}.{ext}")).exists())
        .then(|| Seen {
            last: 0,
            kind: String::new(),
            name: subagent_name("", id),
            id: id.to_string(),
        })
}

/// What a waiting agent waits on, and whether it still runs.
#[derive(Clone, Debug, PartialEq)]
struct Wait {
    tasks: Vec<String>,
    runs: Option<bool>,
}

/// One sub-agent's record.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub last: u64,
    pub kind: String,
    pub name: String,
    pub id: String,
}

fn parse_seen(text: &str) -> Option<Seen> {
    let line = text.strip_suffix('\n')?;
    let mut f = line.split('\t');
    if f.next()? != "1" {
        return None;
    }
    let last = f.next()?.parse().ok()?;
    let (kind, name, id) = (f.next()?, f.next()?, f.next()?);
    if f.next().is_some() {
        return None;
    }
    Some(Seen {
        last,
        kind: kind.to_string(),
        name: name.to_string(),
        id: id.to_string(),
    })
}

fn told(path: &Path, last: u64) -> u8 {
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    let mut f = text.split_whitespace();
    match (f.next().and_then(|l| l.parse().ok()), f.next()) {
        (Some(level), Some(at)) if at == last.to_string() => level,
        _ => 0,
    }
}

fn minutes(secs: u64) -> String {
    let m = secs / 60;
    if m < 120 {
        format!("{m} minutes")
    } else {
        format!("{} h {} min", m / 60, m % 60)
    }
}

/// Whether any of a waiting agent's tasks still runs (`None`: cannot
/// tell); asked only of agents past the figure.
pub type Runs<'a> = dyn Fn(&[String]) -> Option<bool> + 'a;

/// The main agent's check: the sub-agents of `session` quiet for at least
/// `quiet_minutes`, each told once per quiet spell and once more at three
/// times the figure, most quiet first. An agent that stopped to wait on
/// its own background work is left out while `runs` says that work still
/// runs. `None` when there is nothing new, the watch is off (0), or the
/// last check was under [`CHECK_EVERY`] ago.
pub fn check(
    state: &Path,
    session: &str,
    quiet_minutes: u64,
    now: u64,
    runs: &Runs,
) -> Option<String> {
    let session = session.trim();
    if quiet_minutes == 0 || session.is_empty() {
        return None;
    }
    let dir = session_dir(state, session);
    let stamp = dir.join(".check");
    match std::fs::read_to_string(&stamp) {
        Ok(t) => {
            let at: u64 = t.trim().parse().unwrap_or(0);
            if now.saturating_sub(at) < CHECK_EVERY && at <= now {
                return None;
            }
        }
        // No sub-agent was ever seen in this session: nothing to read.
        Err(_) if !dir.is_dir() => return None,
        Err(_) => {}
    }
    let _ = std::fs::write(&stamp, now.to_string());
    let figure = quiet_minutes * 60;
    let mut found: Vec<(u64, u8, Seen, Option<Wait>)> = Vec::new();
    for e in std::fs::read_dir(&dir).ok()?.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("seen") {
            continue;
        }
        // A half-written record does not parse; it is read at the next check.
        let Some(rec) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| parse_seen(&t))
        else {
            continue;
        };
        let quiet = now.saturating_sub(rec.last);
        let told_file = path.with_extension("told");
        let before = told(&told_file, rec.last);
        let level = if quiet >= 3 * figure && before < 2 {
            2
        } else if quiet >= figure && before < 1 {
            1
        } else {
            continue;
        };
        let wait = std::fs::read_to_string(path.with_extension("wait"))
            .ok()
            .map(|t| {
                let tasks: Vec<String> = t.split_whitespace().map(str::to_string).collect();
                let runs = if tasks.is_empty() { None } else { runs(&tasks) };
                Wait { tasks, runs }
            });
        // Waiting on work that still runs: not quiet (Vigil watches that
        // work); asked again at the next check.
        if wait.as_ref().is_some_and(|w| w.runs == Some(true)) {
            continue;
        }
        let _ = std::fs::write(&told_file, format!("{level} {}", rec.last));
        found.push((quiet, level, rec, wait));
    }
    if found.is_empty() {
        return None;
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.name.cmp(&b.2.name)));
    let lines: Vec<String> = found
        .iter()
        .map(|(quiet, level, r, wait)| {
            let who = format!("- `{}` ({}, agent id {})", r.name, r.kind, r.id);
            if let Some(w) = wait {
                let still = if *level == 2 { "STILL " } else { "" };
                let tasks = if w.tasks.is_empty() {
                    "its own background run".to_string()
                } else {
                    format!("its own background run ({})", w.tasks.join(", "))
                };
                let seen = match w.runs {
                    Some(_) => "Vigil shows none of it still running, so it may never be woken",
                    _ => "whether that run still goes cannot be seen here (vigil_list shows it)",
                };
                return format!(
                    "{who}: {still}paused {} ago, waiting on {tasks}, and no tool call since; {seen}. Look at its output, then message it or stop it.",
                    minutes(*quiet)
                );
            }
            if *level == 2 {
                format!(
                    "{who}: STILL no tool call, {} now; it is probably stuck on a wait that will not end. Look at its output, then stop it or message it.",
                    minutes(*quiet)
                )
            } else {
                format!("{who}: no tool call for {}", minutes(*quiet))
            }
        })
        .collect();
    Some(format!(
        "Mem-Harness: sub-agents still running or paused with no tool call for {quiet_minutes} minutes or more, most quiet first (one that handed back or was stopped is not listed). One long tool call looks the same (a 25-minute build makes no call until it returns; nor does an agent waiting on its own sub-agent), so check before you act:\n{}",
        lines.join("\n")
    ))
}

/// SessionStart: a fresh start or a resume ends the sub-agents of the
/// process before it, so this session's records go; after a compact they
/// stay. Session folders with nothing newer than [`KEEP`] are removed.
pub fn sweep(state: &Path, session: &str, source: &str) {
    let session = session.trim();
    if !session.is_empty() && matches!(source, "startup" | "resume") {
        let _ = std::fs::remove_dir_all(session_dir(state, session));
    }
    let Ok(dirs) = std::fs::read_dir(state.join("agents")) else {
        return;
    };
    let now = SystemTime::now();
    let age = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
    };
    for d in dirs.flatten() {
        let path = d.path();
        if !path.is_dir() {
            continue;
        }
        let mut newest = age(&path);
        if let Ok(files) = std::fs::read_dir(&path) {
            for f in files.flatten() {
                newest = match (newest, age(&f.path())) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
        }
        if newest.is_some_and(|a| a > KEEP) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mh-quiet-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    const M: u64 = 60;

    /// No Vigil: whether a waited-on task runs cannot be told.
    fn none(_: &[String]) -> Option<bool> {
        None
    }
    const NONE: fn(&[String]) -> Option<bool> = none;

    /// The field's case (slice A made a stop to wait silent): a sub-agent
    /// that ended its turn to wait on its own build is out of sight while
    /// the build runs, and is told when that work has ended (or nothing
    /// can see it) and it was never woken. Before, a waiting agent's
    /// record was removed and the watch never saw it again.
    #[test]
    fn an_agent_that_stopped_to_wait_and_was_never_woken_is_told() {
        let st = state("waiting");
        let t0 = 1_000_000;
        seen(&st, "s1", "a1b2c3d4e5", "lane-builder", t0);
        // The stop's input names no type: the one its calls gave is kept.
        waiting(
            &st,
            "s1",
            "a1b2c3d4e5",
            "",
            &["bwhbz6krd".to_string()],
            t0 + 5 * M,
        );
        let running = std::cell::Cell::new(Some(true));
        let asked = std::cell::RefCell::new(Vec::new());
        let runs = |ids: &[String]| {
            asked.borrow_mut().push(ids.to_vec());
            running.get()
        };
        // Its build still runs: not quiet, however long.
        assert!(check(&st, "s1", 30, t0 + 40 * M, &runs).is_none());
        assert_eq!(asked.borrow()[0], ["bwhbz6krd"]);
        // The build ended and nothing woke it.
        running.set(Some(false));
        let t = check(&st, "s1", 30, t0 + 45 * M, &runs).unwrap();
        assert!(
            t.contains("- `lane-builder-b2c3d4e5` (lane-builder, agent id a1b2c3d4e5): paused 40 minutes ago, waiting on its own background run (bwhbz6krd), and no tool call since; Vigil shows none of it still running, so it may never be woken."),
            "{t}"
        );
        assert!(
            check(&st, "s1", 30, t0 + 50 * M, &runs).is_none(),
            "told once"
        );
        let t = check(&st, "s1", 30, t0 + 100 * M, &runs).unwrap();
        assert!(t.contains("STILL paused 95 minutes ago, waiting on"), "{t}");
        // A call (woken) ends the wait: an ordinary record again.
        seen(&st, "s1", "a1b2c3d4e5", "lane-builder", t0 + 101 * M);
        assert!(!session_dir(&st, "s1").join("a1b2c3d4e5.wait").exists());
        // Without Vigil the wait is told at the figure, saying it cannot see.
        waiting(
            &st,
            "s1",
            "a1b2c3d4e5",
            "lane-builder",
            &["b2".to_string()],
            t0 + 102 * M,
        );
        let t = check(&st, "s1", 30, t0 + 140 * M, &NONE).unwrap();
        assert!(
            t.contains("cannot be seen here (vigil_list shows it)"),
            "{t}"
        );
        // The final stop forgets it.
        gone(&st, "s1", "a1b2c3d4e5");
        assert!(!session_dir(&st, "s1").join("a1b2c3d4e5.wait").exists());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn a_quiet_agent_is_told_once_then_once_more_plainly_at_three_times() {
        let st = state("once");
        let t0 = 1_000_000;
        seen(&st, "s1", "a1b2c3d4e5", "Explore", t0);
        assert!(check(&st, "s1", 30, t0 + 29 * M, &NONE).is_none());
        let t = check(&st, "s1", 30, t0 + 40 * M, &NONE).unwrap();
        assert!(
            t.contains(
                "- `explore-b2c3d4e5` (Explore, agent id a1b2c3d4e5): no tool call for 40 minutes"
            ),
            "{t}"
        );
        assert!(t.contains("25-minute build"), "{t}");
        // Told once per spell, past the throttle too.
        assert!(check(&st, "s1", 30, t0 + 50 * M, &NONE).is_none());
        assert!(check(&st, "s1", 30, t0 + 80 * M, &NONE).is_none());
        let t = check(&st, "s1", 30, t0 + 95 * M, &NONE).unwrap();
        assert!(t.contains("STILL no tool call, 95 minutes now"), "{t}");
        assert!(check(&st, "s1", 30, t0 + 200 * M, &NONE).is_none());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn a_start_is_kept_once_and_forgotten_at_the_stop() {
        let st = state("start");
        assert_eq!(start_of(&st, "s1", "a1"), None);
        started(&st, "s1", "a1", 100);
        started(&st, "s1", "a1", 200);
        assert_eq!(
            start_of(&st, "s1", "a1"),
            Some(100),
            "the first start stands"
        );
        assert_eq!(start_of(&st, "s2", "a1"), None, "per session");
        started(&st, "", "a1", 5);
        assert_eq!(start_of(&st, "", "a1"), None);
        gone(&st, "s1", "a1");
        assert_eq!(start_of(&st, "s1", "a1"), None);
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn the_check_runs_at_most_every_few_minutes() {
        let st = state("throttle");
        let t0 = 1_000_000;
        seen(&st, "s1", "a1", "Explore", t0);
        assert!(check(&st, "s1", 30, t0 + 29 * M, &NONE).is_none());
        // 30 minutes passed, but the last check was a minute ago.
        assert!(check(&st, "s1", 30, t0 + 30 * M, &NONE).is_none());
        assert!(check(&st, "s1", 30, t0 + 29 * M + CHECK_EVERY, &NONE).is_some());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn a_call_ends_the_spell_and_a_new_one_is_told_anew() {
        let st = state("spell");
        let t0 = 1_000_000;
        seen(&st, "s1", "a1", "builder", t0);
        assert!(check(&st, "s1", 30, t0 + 31 * M, &NONE).is_some());
        seen(&st, "s1", "a1", "builder", t0 + 35 * M);
        assert!(check(&st, "s1", 30, t0 + 60 * M, &NONE).is_none());
        let t = check(&st, "s1", 30, t0 + 70 * M, &NONE).unwrap();
        assert!(t.contains("no tool call for 35 minutes"), "{t}");
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn most_quiet_first_and_stopped_agents_and_other_sessions_are_left_out() {
        let st = state("order");
        let t0 = 1_000_000;
        seen(&st, "s1", "aaaa1111", "Explore", t0 + 10 * M);
        seen(&st, "s1", "bbbb2222", "reviewer", t0);
        seen(&st, "s1", "cccc3333", "Explore", t0);
        gone(&st, "s1", "cccc3333");
        seen(&st, "s2", "dddd4444", "Explore", t0);
        let t = check(&st, "s1", 30, t0 + 50 * M, &NONE).unwrap();
        let (b, a) = (t.find("bbbb2222").unwrap(), t.find("aaaa1111").unwrap());
        assert!(b < a, "{t}");
        assert!(!t.contains("cccc3333") && !t.contains("dddd4444"), "{t}");
        // Off.
        assert!(check(&st, "s2", 0, t0 + 500 * M, &NONE).is_none());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn a_restart_drops_the_sessions_agents_and_a_compact_keeps_them() {
        let st = state("sweep");
        let t0 = 1_000_000;
        seen(&st, "s1", "a1", "Explore", t0);
        sweep(&st, "s1", "compact");
        assert!(check(&st, "s1", 30, t0 + 40 * M, &NONE).is_some());
        seen(&st, "s1", "a2", "Explore", t0);
        sweep(&st, "s1", "resume");
        assert!(check(&st, "s1", 30, t0 + 500 * M, &NONE).is_none());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn a_half_written_record_is_skipped() {
        assert!(parse_seen("1\t100\tExplore\texplore-1\ta1").is_none());
        assert_eq!(
            parse_seen("1\t100\tExplore\texplore-1\ta1\n").unwrap().last,
            100
        );
        assert_eq!(plain("a\tb\nc"), "a b c");
    }
}
