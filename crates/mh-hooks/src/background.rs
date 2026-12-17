//! Whether a sub-agent's stop is interim: it ended its turn to wait on
//! background work of its own, and will be woken when that work reports.
//!
//! Field report of 2026-12-10 and 2026-12-11: a lane agent that starts its
//! build in the background and ends its turn to wait ("Waiting for the
//! build's notification.") was saved and announced as a hand-back each
//! time: five lines in ten minutes, three files for one agent, none a
//! report. Claude Code tells the two apart in its own task notification
//! ("waiting on its own background work ... the result below may be
//! interim"); this module does the same from what the hook can read.
//!
//! Which tasks are the agent's own comes from its session record: the
//! host's `toolUseResult.backgroundTaskId` on a tool result, or a line of a
//! tool result that starts with the host's words for a task it started
//! ("Command running in background with ID: X", "Command was moved to the
//! background (ID: X)", "Command did not complete within its 120s timeout
//! and was moved to the background (ID: X)", "Monitor started (task X,
//! ..."). Only the start of a line counts, so an agent that greps records
//! holding those words starts nothing. Field report of 2026-12-17: a
//! command moved to the background after its time limit carries what it
//! printed first, so its words were on the third line and the stop was
//! announced as a hand-back.
//!
//! Whether one still runs, first that applies:
//! 1. the stop input's `background_tasks` (not in Claude Code's public docs;
//!    seen in 2.1.337 and later; the whole session's list): an own task
//!    listed with status `running`;
//! 2. else the record: no `<task-notification>` with a `<status>` for it
//!    (a Monitor event has none), no `TaskStop` or `KillShell` of it, no
//!    `task_status` attachment saying it ended, and for a Monitor not past
//!    its expiry; and when Vigil is configured, `vigil list --all --json`
//!    for the session does not show it ended (`gone`, `finished`,
//!    `expired`). Vigil also adds a task shell it shows running whose
//!    owner is this agent and that the record does not show ended. Without
//!    Vigil, the record alone decides.
//!
//! A doubt is resolved toward "final": a stop wrongly taken as final saves
//! a file as before; one wrongly taken as interim would hold back a report.

use mh_core::Config;
use mh_json::Value;
use std::path::Path;
use std::time::Duration;

/// The command runner (program, args, folder, timeout).
pub use crate::brief::Runner;

/// How long Vigil is given to answer.
const VIGIL_TIMEOUT: Duration = Duration::from_secs(3);
/// A Monitor past its expiry by this many seconds is taken as ended.
const EXPIRY_GRACE: u64 = 60;

/// One task the agent started, as its record shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: String,
    /// Unix seconds after which it has ended by itself (a Monitor's expiry).
    pub expires: Option<u64>,
}

/// What a record says: the tasks the agent started (in order, once each)
/// and the ids it saw end.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    pub started: Vec<Task>,
    pub ended: Vec<String>,
}

/// The id after `prefix` in `text`, up to the first character that cannot
/// be in a task id.
fn id_after<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let at = text.find(prefix)? + prefix.len();
    let rest = &text[at..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    Some(&rest[..end]).filter(|s| !s.is_empty())
}

/// The task a tool result's text says was started, by the host's words at
/// the start of one of its lines. A command moved to the background after
/// its time limit carries what it printed so far first (a field record:
/// two lines of `git status --short`, then "Command was moved to the
/// background (ID: ...)"), so every line is read; a line that only quotes
/// the words further in (a grep over records) starts nothing.
fn started_by(text: &str) -> Option<(String, Option<u64>)> {
    text.lines().find_map(started_by_line)
}

/// [`started_by`] for one line.
fn started_by_line(line: &str) -> Option<(String, Option<u64>)> {
    let first = line.trim_start();
    if first.starts_with("Command running in background with ID: ") {
        return id_after(first, "with ID: ").map(|i| (i.to_string(), None));
    }
    if first.starts_with("Command was moved to the background (ID: ")
        || (first.starts_with("Command did not complete within its ")
            && first.contains("moved to the background (ID: "))
    {
        return id_after(first, "background (ID: ").map(|i| (i.to_string(), None));
    }
    if first.starts_with("Monitor started (task ") {
        let id = id_after(first, "Monitor started (task ")?;
        return Some((id.to_string(), expiry_secs(first)));
    }
    None
}

/// "expires in 30m" -> 1800.
fn expiry_secs(text: &str) -> Option<u64> {
    let at = text.find("expires in ")? + "expires in ".len();
    let rest = &text[at..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let n: u64 = digits.parse().ok()?;
    match rest[digits.len()..].chars().next()? {
        's' => Some(n),
        'm' => Some(n * 60),
        'h' => Some(n * 3600),
        _ => None,
    }
}

/// The ids of `<task-notification>` blocks in `text` that carry a status
/// (a task that ended; a Monitor event has none).
fn ended_in(text: &str, out: &mut Vec<String>) {
    for block in text.split("<task-notification>").skip(1) {
        let block = block.split("</task-notification>").next().unwrap_or(block);
        let tag = |k: &str| -> Option<String> {
            let open = format!("<{k}>");
            let at = block.find(&open)? + open.len();
            let end = block[at..].find(&format!("</{k}>"))?;
            Some(block[at..at + end].trim().to_string())
        };
        if let (Some(id), Some(status)) = (tag("task-id"), tag("status")) {
            if !id.is_empty() && !status.is_empty() {
                out.push(id);
            }
        }
    }
}

/// The text of a message content: a string, or the `text` items of a list.
fn texts(content: &Value) -> Vec<&str> {
    match content {
        Value::Str(s) => vec![s.as_str()],
        Value::Array(items) => items
            .iter()
            .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect(),
        _ => Vec::new(),
    }
}

/// A record entry's time (`2026-12-10T10:40:12.490Z`) in Unix seconds.
fn entry_time(v: &Value) -> Option<u64> {
    let t = v.get("timestamp").and_then(Value::as_str)?;
    let head = t.get(..19)?;
    mh_core::inbox::parse_utc(&format!("{head}Z"))
}

/// Read the tasks a session record (or its tail) shows started and ended.
pub fn seen(record: &str) -> Seen {
    const MARKS: &[&str] = &[
        "background",
        "Monitor started",
        "task-notification",
        "task_status",
        "TaskStop",
        "KillShell",
    ];
    let mut s = Seen::default();
    for line in record.lines() {
        if !MARKS.iter().any(|m| line.contains(m)) {
            continue;
        }
        let Ok(v) = mh_json::parse(line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("assistant") => {
                let items = v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array);
                for c in items.into_iter().flatten() {
                    if c.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let name = c.get("name").and_then(Value::as_str).unwrap_or("");
                    let base = name.rsplit("__").next().unwrap_or(name);
                    if base == "TaskStop" || base == "KillShell" {
                        let input = c.get("input");
                        for k in ["task_id", "shell_id", "id"] {
                            if let Some(id) = input.and_then(|i| i.get(k)).and_then(Value::as_str) {
                                s.ended.push(id.trim().to_string());
                            }
                        }
                    }
                }
            }
            Some("user") => {
                let Some(content) = v.get("message").and_then(|m| m.get("content")) else {
                    continue;
                };
                for t in texts(content) {
                    ended_in(t, &mut s.ended);
                }
                let mut add = |id: String, life: Option<u64>| {
                    let expires = life.and_then(|l| entry_time(&v).map(|t| t + l));
                    if !s.started.iter().any(|t| t.id == id) {
                        s.started.push(Task { id, expires });
                    }
                };
                // The host's own field for a command it moved to (or ran
                // in) the background: no wording to match.
                if let Some(id) = v
                    .get("toolUseResult")
                    .and_then(|r| r.get("backgroundTaskId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|i| !i.is_empty())
                {
                    add(id.to_string(), None);
                }
                for item in content.as_array().into_iter().flatten() {
                    if item.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    let Some(c) = item.get("content") else {
                        continue;
                    };
                    let Some(first) = texts(c).into_iter().next() else {
                        continue;
                    };
                    if let Some((id, life)) = started_by(first) {
                        add(id, life);
                    }
                }
            }
            Some("attachment") => {
                let Some(a) = v.get("attachment") else {
                    continue;
                };
                match a.get("type").and_then(Value::as_str) {
                    Some("task_status") => {
                        let status = a.get("status").and_then(Value::as_str).unwrap_or("");
                        if let (false, Some(id)) =
                            (status == "running", a.get("taskId").and_then(Value::as_str))
                        {
                            s.ended.push(id.to_string());
                        }
                    }
                    _ => {
                        if let Some(p) = a.get("prompt").and_then(Value::as_str) {
                            ended_in(p, &mut s.ended);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    s
}

/// One process group Vigil watches, as `vigil list --json` shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub id: String,
    /// `task` (a shell the host started for a tool call), `detached`, ...
    pub class: String,
    /// `<agent type> <agent id>`, `main` or `unknown`.
    pub owner: String,
    pub state: String,
    pub command: String,
    pub age_secs: u64,
    /// The process group id (on Windows the console's first process).
    pub pgid: i64,
}

impl Group {
    /// Whether this group was started by sub-agent `agent_id`.
    pub fn owned_by(&self, agent_id: &str) -> bool {
        let id = agent_id.trim();
        !id.is_empty() && self.owner.rsplit(' ').next() == Some(id)
    }

    /// Whether it still runs (Vigil's state is not one of an end).
    pub fn runs(&self) -> bool {
        !ended_state(&self.state)
    }
}

/// Vigil's groups of the session, from `vigil list --session <id> --all
/// --json`. None when Vigil is not configured, not installed or does not
/// answer.
pub fn vigil_list(cfg: &Config, project: &Path, session: &str, run: &Runner) -> Option<Vec<Group>> {
    let b = cfg.backend("vigil")?;
    let program = b
        .ready
        .as_ref()
        .and_then(|r| r.command.first().cloned())
        .unwrap_or_else(|| b.command.clone());
    if program.is_empty() || session.is_empty() {
        return None;
    }
    let args = ["list", "--session", session, "--all", "--json"];
    let out = run(&program, &args, project, VIGIL_TIMEOUT).ok()?;
    if out.code != Some(0) {
        return None;
    }
    let v = mh_json::parse(out.stdout.trim()).ok()?;
    Some(
        v.get("groups")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|g| {
                let s = |k: &str| g.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                let id = s("id");
                (!id.is_empty()).then(|| Group {
                    id,
                    class: s("class"),
                    owner: s("owner"),
                    state: s("state"),
                    command: s("command"),
                    age_secs: g
                        .get("age_secs")
                        .and_then(Value::as_i64)
                        .map_or(0, |n| n.max(0) as u64),
                    pgid: g.get("pgid").and_then(Value::as_i64).unwrap_or(0),
                })
            })
            .collect(),
    )
}

/// [`vigil_list`] as (id, state).
fn vigil_groups(
    cfg: &Config,
    project: &Path,
    session: &str,
    run: &Runner,
) -> Option<Vec<(String, String)>> {
    vigil_list(cfg, project, session, run)
        .map(|gs| gs.into_iter().map(|g| (g.id, g.state)).collect())
}

/// A Vigil state that means the task has ended: `gone`, `finished`,
/// `expired`, or Vigil 0.2.0's `..., shell exited <code>` (its shell has
/// exited, so the host has told its agent; what it started may still run,
/// but nobody waits on that).
fn ended_state(state: &str) -> bool {
    ["gone", "finished", "expired"]
        .iter()
        .any(|p| state.starts_with(p))
        || state.contains("shell exited")
}

/// Whether any of `ids` (tasks a sub-agent stopped to wait on) still runs,
/// by Vigil's list of the session: `Some(true)` when Vigil lists one in a
/// state that has not ended (any of 0.2.0's states, `polling` among its
/// findings, counts as not ended), `Some(false)` when it answered and
/// lists none of them so, `None` when Vigil cannot tell (not configured,
/// not installed, no answer).
pub fn vigil_runs(
    cfg: &Config,
    project: &Path,
    session: &str,
    ids: &[String],
    run: &Runner,
) -> Option<bool> {
    let groups = vigil_groups(cfg, project, session, run)?;
    Some(
        groups
            .iter()
            .any(|(id, state)| ids.contains(id) && !ended_state(state)),
    )
}

/// The agent's own background tasks still running at this stop (see the
/// module text). Empty: the stop is final.
pub fn live(
    cfg: &Config,
    project: &Path,
    v: &Value,
    record: &str,
    now: u64,
    run: &Runner,
) -> Vec<String> {
    let seen = seen(record);
    if let Some(list) = v.get("background_tasks").and_then(Value::as_array) {
        let running = |id: &str| {
            list.iter().any(|t| {
                t.get("id").and_then(Value::as_str) == Some(id)
                    && t.get("status").and_then(Value::as_str) == Some("running")
            })
        };
        return seen
            .started
            .iter()
            .filter(|t| running(&t.id))
            .map(|t| t.id.clone())
            .collect();
    }
    let mut open: Vec<String> = seen
        .started
        .iter()
        .filter(|t| !seen.ended.contains(&t.id))
        .filter(|t| t.expires.is_none_or(|e| now <= e + EXPIRY_GRACE))
        .map(|t| t.id.clone())
        .collect();
    let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim();
    let (session, agent) = (field("session_id"), field("agent_id"));
    let Some(groups) = vigil_list(cfg, project, session, run) else {
        return open;
    };
    open.retain(|id| !groups.iter().any(|g| g.id == *id && !g.runs()));
    // A task shell the host started for this agent that Vigil still sees
    // running, though the record did not show its start: the agent will be
    // woken when it ends. Only task shells count (a detached server it
    // left behind wakes nobody), and none the record shows ended.
    for g in &groups {
        if g.class == "task"
            && g.owned_by(agent)
            && g.runs()
            && !seen.ended.contains(&g.id)
            && !open.contains(&g.id)
        {
            open.push(g.id.clone());
        }
    }
    open
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Entries shaped as in a real lane builder's record (Claude Code
    /// 2.1.345, 2026-12-10), ids and paths shortened.
    pub const BUILD: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_b1","name":"Bash","input":{"command":"cargo test > run.log 2>&1","description":"Build and run the measuring test","run_in_background":true}}]},"timestamp":"2026-12-10T10:00:00.000Z"}"#;
    pub const BUILD_STARTED: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_b1","type":"tool_result","content":"Command running in background with ID: bwhbz6krd. Output is being written to: C:\\Users\\u\\AppData\\Local\\Temp\\claude\\p\\s\\tasks\\bwhbz6krd.output. You will be notified when it completes \u2014 do not poll that file or sleep while waiting.","is_error":false}]},"timestamp":"2026-12-10T10:00:01.000Z"}"#;
    pub const WAITING: &str = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Waiting for the build's notification."}]},"timestamp":"2026-12-10T10:00:02.000Z"}"#;
    pub const BUILD_DONE: &str = r#"{"type":"user","message":{"role":"user","content":"[SYSTEM NOTIFICATION - NOT USER INPUT]\nThis is an automated background-task event, NOT a message from the user.\n\n<task-notification>\n<task-id>bwhbz6krd</task-id>\n<tool-use-id>toolu_b1</tool-use-id>\n<output-file>C:\\Users\\u\\tasks\\bwhbz6krd.output</output-file>\n<status>completed</status>\n<summary>Background command \"Build and run the measuring test\" completed (exit code 0)</summary>\n</task-notification>"},"timestamp":"2026-12-10T10:09:00.000Z"}"#;
    const MOVED: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_m1","type":"tool_result","content":"Command was moved to the background (ID: bycnorbqm) after running for 180s. Output is being written to: C:\\x\\bycnorbqm.output. You will be notified when it completes."}]},"timestamp":"2026-12-10T10:00:03.000Z"}"#;
    const TIMED_OUT: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_t1","type":"tool_result","content":[{"type":"text","text":"Command did not complete within its 120s timeout and was moved to the background (ID: bk8e0o11r). Output is being written to: C:\\x\\bk8e0o11r.output."}]}]},"timestamp":"2026-12-10T10:00:04.000Z"}"#;
    const MONITOR: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_w1","type":"tool_result","content":"Monitor started (task b988hbs9c, expires in 30m unless the source ends first; you get one notice at expiry \u2014 re-arm if you still need the watch). You will be notified on each event."}]},"timestamp":"2026-12-10T10:00:05.000Z"}"#;
    const MONITOR_EVENT: &str = r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>b988hbs9c</task-id>\n<summary>Monitor event: \"build finishes\"</summary>\n<event>exit 0</event>\n</task-notification>"},"timestamp":"2026-12-10T10:05:00.000Z"}"#;
    const MONITOR_END: &str = r#"{"type":"attachment","attachment":{"type":"queued_command","prompt":"<task-notification>\n<task-id>b988hbs9c</task-id>\n<tool-use-id>toolu_w1</tool-use-id>\n<status>completed</status>\n<summary>Monitor \"build finishes\" stream ended</summary>\n</task-notification>"},"timestamp":"2026-12-10T10:05:01.000Z"}"#;
    const STOP_TASK: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_s1","name":"TaskStop","input":{"task_id":"bk8e0o11r"}}]},"timestamp":"2026-12-10T10:06:00.000Z"}"#;
    /// A grep over other records: the words are inside a result, not at its start.
    const GREP: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_g1","type":"tool_result","content":"a.jsonl:12: Command running in background with ID: bzzzzzzzz. Output"}]},"timestamp":"2026-12-10T10:00:06.000Z"}"#;

    /// A command moved to the background after its time limit, as a field
    /// record (Claude Code 2.1.348, 2026-12-16) has it: what it printed
    /// first, then the host's words, and the host's own field.
    pub const MOVED_AFTER_OUTPUT: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_p1","type":"tool_result","content":" M crates/m/src/a.rs\n M crates/m/src/b.rs\nCommand was moved to the background (ID: bomtudrbd) after running for 180s. Output is being written to: C:\\x\\tasks\\bomtudrbd.output. You will be notified when it completes. It is running now: do not start a second copy while it runs.\nSession cwd remains D:\\p; directory changes made by the backgrounded command do not apply to subsequent commands.","is_error":false}]},"timestamp":"2026-12-10T10:00:07.000Z","toolUseResult":{"stdout":" M crates/m/src/a.rs\n M crates/m/src/b.rs","stderr":"","interrupted":false,"backgroundTaskId":"bomtudrbd","timedOutAfterMs":180000}}"#;

    /// The field's fault (2026-12-17): the start of a command moved to the
    /// background after it printed something was missed, and the stop to
    /// wait on it was announced as a hand-back. Found by the host's field,
    /// and by the words on a later line when the field is not there.
    #[test]
    fn a_command_moved_to_the_background_after_output_is_the_agents_own() {
        let s = seen(&lines(&[MOVED_AFTER_OUTPUT]));
        assert_eq!(s.started.len(), 1);
        assert_eq!(s.started[0].id, "bomtudrbd");
        let no_field = MOVED_AFTER_OUTPUT.replace("\"backgroundTaskId\":\"bomtudrbd\",", "");
        assert!(!no_field.contains("backgroundTaskId"));
        let s = seen(&lines(&[&no_field]));
        assert_eq!(s.started[0].id, "bomtudrbd");
        let stop = r#"{"session_id":"s1","agent_id":"a1"}"#;
        assert_eq!(
            at(&[MOVED_AFTER_OUTPUT, WAITING], stop, T0 + 60),
            ["bomtudrbd"]
        );
        // A grep that quotes the words inside a line still starts nothing.
        assert!(seen(&lines(&[GREP])).started.is_empty());
    }

    /// Vigil's list names the agent as owner of a task shell it still
    /// runs: the stop is a pause though the record shows no start. A
    /// detached process it left, another agent's task and an ended task
    /// do not count.
    #[test]
    fn vigil_names_a_running_task_of_the_agent() {
        let cfg = Config::builtin();
        let v = mh_json::parse(r#"{"session_id":"s1","agent_id":"a1"}"#).unwrap();
        let rec = lines(&[WAITING]);
        let vigil = |_: &str, _: &[&str], _: &Path, _: Duration| {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: r#"{"groups":[{"id":"bmine1","class":"task","owner":"lane-builder a1","state":"busy","command":"cargo test","age_secs":90,"pgid":4242},{"id":"bdet1","class":"detached","owner":"lane-builder a1","state":"busy"},{"id":"bother","class":"task","owner":"lane-builder a2","state":"busy"},{"id":"bdone","class":"task","owner":"lane-builder a1","state":"gone (exit 0)"}]}"#.into(),
                stderr: String::new(),
            })
        };
        assert_eq!(live(&cfg, Path::new("."), &v, &rec, T0, &vigil), ["bmine1"]);
        let g = vigil_list(&cfg, Path::new("."), "s1", &vigil).unwrap();
        assert_eq!((g[0].pgid, g[0].age_secs), (4242, 90));
        assert!(g[0].owned_by("a1") && !g[0].owned_by("a") && !g[2].owned_by("a1"));
        assert!(live(&cfg, Path::new("."), &v, &rec, T0, &no_vigil).is_empty());
    }

    fn lines(ls: &[&str]) -> String {
        ls.join("\n") + "\n"
    }

    fn no_vigil(_: &str, _: &[&str], _: &Path, _: Duration) -> Result<crate::CmdOut, String> {
        Err("vigil not found on PATH".into())
    }

    fn at(rec: &[&str], input: &str, now: u64) -> Vec<String> {
        let v = mh_json::parse(input).unwrap();
        live(
            &Config::builtin(),
            Path::new("."),
            &v,
            &lines(rec),
            now,
            &no_vigil,
        )
    }

    const T0: u64 = 1_796_896_800; // 2026-12-10T10:00:00Z

    #[test]
    fn starts_and_ends_are_read_from_the_records_own_shapes() {
        let s = seen(&lines(&[
            BUILD,
            BUILD_STARTED,
            MOVED,
            TIMED_OUT,
            MONITOR,
            GREP,
            MONITOR_EVENT,
        ]));
        let ids: Vec<&str> = s.started.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["bwhbz6krd", "bycnorbqm", "bk8e0o11r", "b988hbs9c"]);
        assert_eq!(s.started[3].expires, Some(T0 + 5 + 1800));
        assert!(s.ended.is_empty(), "a Monitor event is not an end");
        let s = seen(&lines(&[BUILD_DONE, MONITOR_END, STOP_TASK]));
        assert_eq!(s.ended, ["bwhbz6krd", "b988hbs9c", "bk8e0o11r"]);
    }

    /// Without the host's list, the record decides: a stop while its build
    /// runs is interim, after the notification it is final.
    #[test]
    fn the_record_alone_tells_a_wait_from_a_hand_back() {
        let stop = r#"{"session_id":"s1","agent_id":"a1"}"#;
        assert_eq!(
            at(&[BUILD, BUILD_STARTED, WAITING], stop, T0 + 60),
            ["bwhbz6krd"]
        );
        assert!(at(&[BUILD, BUILD_STARTED, WAITING, BUILD_DONE], stop, T0 + 600).is_empty());
        assert!(at(&[GREP, WAITING], stop, T0).is_empty());
        assert!(at(&[TIMED_OUT, STOP_TASK], stop, T0).is_empty());
        // A Monitor past its expiry has ended by itself.
        assert_eq!(at(&[MONITOR], stop, T0 + 600), ["b988hbs9c"]);
        assert!(at(&[MONITOR], stop, T0 + 5 + 1800 + EXPIRY_GRACE + 1).is_empty());
        // A task_status attachment (after a compact) saying it ended.
        let status = r#"{"type":"attachment","attachment":{"type":"task_status","taskId":"bwhbz6krd","taskType":"local_bash","status":"completed"}}"#;
        assert!(at(&[BUILD_STARTED, status], stop, T0).is_empty());
    }

    /// The host's `background_tasks` (the whole session's) decides when it
    /// is there: only the agent's own tasks count, and only `running` ones.
    #[test]
    fn the_hosts_list_decides_when_present() {
        let rec = [BUILD, BUILD_STARTED, WAITING];
        let with = |list: &str| {
            format!(r#"{{"session_id":"s1","agent_id":"a1","background_tasks":[{list}]}}"#)
        };
        let mine = r#"{"id":"bwhbz6krd","type":"local_bash","status":"running"}"#;
        let other = r#"{"id":"bother123","type":"local_bash","status":"running"}"#;
        let me = r#"{"id":"a1","type":"subagent","status":"running"}"#;
        assert_eq!(
            at(&rec, &with(&format!("{mine},{other},{me}")), T0),
            ["bwhbz6krd"]
        );
        assert!(at(&rec, &with(&format!("{other},{me}")), T0).is_empty());
        assert!(at(&rec, &with(&mine.replace("running", "completed")), T0).is_empty());
        // The host still runs it though the record has its notification.
        assert_eq!(
            at(&[BUILD_STARTED, BUILD_DONE], &with(mine), T0),
            ["bwhbz6krd"]
        );
    }

    /// With Vigil configured and no host list, a task Vigil shows ended is
    /// not waited on; Vigil missing or broken leaves the record's answer.
    #[test]
    fn vigil_can_say_a_task_ended() {
        let cfg = Config::builtin();
        let v = mh_json::parse(r#"{"session_id":"s1","agent_id":"a1"}"#).unwrap();
        let rec = lines(&[BUILD_STARTED, MOVED, WAITING]);
        let asked = std::sync::Mutex::new(Vec::new());
        let vigil = |p: &str, a: &[&str], _: &Path, _: Duration| {
            asked.lock().unwrap().push(format!("{p} {}", a.join(" ")));
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: r#"{"groups":[{"id":"bwhbz6krd","state":"gone (exit 0)"},{"id":"bycnorbqm","state":"busy"}]}"#.into(),
                stderr: String::new(),
            })
        };
        assert_eq!(
            live(&cfg, Path::new("."), &v, &rec, T0, &vigil),
            ["bycnorbqm"]
        );
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            ["vigil list --session s1 --all --json"]
        );
        assert_eq!(
            live(&cfg, Path::new("."), &v, &rec, T0, &no_vigil),
            ["bwhbz6krd", "bycnorbqm"]
        );
        // Vigil 0.2.0's states: a task whose shell exited has ended; a wait
        // held busy beside its owner's task, a remote watcher and the
        // `polling` finding's agents are still running.
        let v020 = |_: &str, _: &[&str], _: &Path, _: Duration| {
            Ok(crate::CmdOut {
                code: Some(0),
                stdout: r#"{"groups":[{"id":"bwhbz6krd","state":"idle, shell exited 0"},{"id":"bycnorbqm","state":"busy, beside bwhbz6krd"}],"findings":[{"kind":"polling","id":"a1"}]}"#.into(),
                stderr: String::new(),
            })
        };
        assert_eq!(
            live(&cfg, Path::new("."), &v, &rec, T0, &v020),
            ["bycnorbqm"]
        );
        let ids = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            vigil_runs(&cfg, Path::new("."), "s1", &ids(&["bwhbz6krd"]), &v020),
            Some(false)
        );
        assert_eq!(
            vigil_runs(&cfg, Path::new("."), "s1", &ids(&["bycnorbqm"]), &v020),
            Some(true)
        );
        assert_eq!(
            vigil_runs(&cfg, Path::new("."), "s1", &ids(&["b1"]), &no_vigil),
            None
        );
        let mut off = cfg.clone();
        off.backends.retain(|b| b.name != "vigil");
        assert_eq!(
            live(&off, Path::new("."), &v, &rec, T0, &vigil).len(),
            2,
            "not configured: not asked"
        );
    }
}
