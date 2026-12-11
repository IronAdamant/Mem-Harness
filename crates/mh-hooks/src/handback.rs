//! Every sub-agent's hand-back, saved to disk by the harness
//! (`brief.save_handbacks`).
//!
//! A sub-agent's last message is the only thing sure to reach its lead: in
//! the field a reviewer's write of its own report file was refused by the
//! host, and after a restart final reports were lost. So the harness writes
//! the hand-back itself, to `.swarmwork/handbacks/` in the project, one file
//! per hand-back, and the lead's next context names who handed back, where
//! the report is, and how many Adsertio claims that agent wrote (and how
//! many carry evidence).
//!
//! Where the text comes from, first that applies:
//! 1. PostToolUse of `SubagentHandback` (Claude Code 2.1.271 and later): the
//!    call's `tool_input.message` is the report. It is saved there, at once,
//!    and SubagentStop does not save the closing text that follows it.
//! 2. SubagentStop: the agent's own session record, when its last tool call
//!    is `SubagentHandback` (the PostToolUse save did not happen).
//! 3. SubagentStop's `last_assistant_message`.
//! 4. The last assistant text in the agent's session record.
//!
//! A stop to wait on the agent's own background work (a build it started
//! and ends its turn to wait for) is interim ([`crate::background`]): it
//! saves nothing and tells the lead nothing; the stop after that work
//! reports saves the one file. A `SubagentHandback` call always ends the
//! run, so its report is saved whatever still runs.
//!
//! The file holds the report and nothing else, ready to file in a lane's
//! folder; its name is the time and the agent's task description as a
//! slug (`20261210T191500Z-skin-widths-build-item-2.md`, from the
//! `description` in the agent's `agent-<id>.meta.json` beside its record),
//! else the agent's name. Who, type, agent id, time and where the text came
//! from go to one line of `index.tsv` beside the files, and the lead's line
//! names the agent, its type and description.
//!
//! Files: `<state>/agents/<session>/<agent id>.handback` marks what was
//! saved for the agent (`<source>\t<hash>\t<path>`), so a stop that is held
//! and comes again saves a changed message once more and the same one never
//! twice; it goes when the agent is let stop. `<state>/agents/<session>/.lead-news`
//! holds the lines for the lead, taken (renamed first) by the main agent's
//! next hook.

use mh_core::identity::subagent_name;
use mh_core::Config;
use mh_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The folder in the project the hand-backs go to.
pub const DIR: &str = ".swarmwork/handbacks";
/// The tool whose call delivers a sub-agent's report.
pub const TOOL: &str = "SubagentHandback";
/// The file, in a session's state folder, of lines for the lead.
pub const NEWS_FILE: &str = ".lead-news";
/// Most claim files read for the count: past it the count is not cheap,
/// and the line leaves it out.
const MAX_CLAIM_FILES: usize = 5000;

/// The agent a hand-back is from.
#[derive(Clone, Debug, PartialEq)]
pub struct Who {
    pub name: String,
    pub kind: String,
    pub id: String,
    /// The task description its lead gave it (empty when not known).
    pub desc: String,
}

impl Who {
    /// From a hook input (`agent_type`, `agent_id`; the description from the
    /// agent's meta file beside its record); `None` for the main agent.
    pub fn of(v: &Value) -> Option<Who> {
        let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim();
        let (kind, id) = (field("agent_type"), field("agent_id"));
        if id.is_empty() {
            return None;
        }
        let desc = crate::context::record_of(v)
            .map(|r| r.with_extension("meta.json"))
            .and_then(|m| description(&m))
            .unwrap_or_default();
        Some(Who {
            name: subagent_name(kind, id),
            kind: kind.to_string(),
            id: id.to_string(),
            desc,
        })
    }
}

/// The `description` of an agent's `agent-<id>.meta.json`.
fn description(meta: &Path) -> Option<String> {
    let mut buf = String::new();
    std::fs::File::open(meta)
        .ok()?
        .take(64 * 1024)
        .read_to_string(&mut buf)
        .ok()?;
    let v = mh_json::parse(buf.trim()).ok()?;
    let d = plain(v.get("description").and_then(Value::as_str)?);
    (!d.is_empty()).then_some(d)
}

/// Lower-case ASCII words joined by `-`, at most 60 characters, cut at a
/// word end: `Skin widths, build item 2` -> `skin-widths-build-item-2`.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for w in s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        let add = w.len() + usize::from(!out.is_empty());
        if out.len() + add > 60 {
            if out.is_empty() {
                out.push_str(&w[..60].to_ascii_lowercase());
            }
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&w.to_ascii_lowercase());
    }
    out
}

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

fn plain(s: &str) -> String {
    s.chars()
        .take(100)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// FNV-1a of the text: the same hand-back is saved once.
fn hash(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.trim().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// Queue a line for the lead of `session` (the main agent), said at its
/// next tool call or prompt.
pub fn tell_lead(state: &Path, session: &str, line: &str) {
    let session = session.trim();
    if session.is_empty() {
        return;
    }
    let dir = crate::quiet::session_dir(state, session);
    let line = line.replace(['\n', '\r'], " ");
    let append = |p: &Path| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
    };
    let file = dir.join(NEWS_FILE);
    if append(&file).is_err() && std::fs::create_dir_all(&dir).is_ok() {
        let _ = append(&file);
    }
}

/// The lines queued for the lead of `session`, removed as they are read
/// (the file is renamed first, so two hooks never both say one). One failed
/// rename (a scanner holding the file) leaves them for the next call.
pub fn take_lead_news(state: &Path, session: &str) -> Vec<String> {
    let session = session.trim();
    if session.is_empty() {
        return Vec::new();
    }
    let dir = crate::quiet::session_dir(state, session);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let taken = dir.join(format!("{NEWS_FILE}.{}-{nanos}", std::process::id()));
    if std::fs::rename(dir.join(NEWS_FILE), &taken).is_err() {
        return Vec::new();
    }
    let text = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect()
}

/// `fs::rename`, retried for up to a second while Windows reports the file
/// busy (os error 5 or 32: a virus scanner holding a fresh file).
fn rename_retrying(from: &Path, to: &Path) -> std::io::Result<()> {
    let until = std::time::Instant::now() + Duration::from_secs(1);
    let mut wait = Duration::from_millis(5);
    loop {
        match std::fs::rename(from, to) {
            Err(e)
                if cfg!(windows)
                    && (e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(32))
                    && std::time::Instant::now() + wait < until =>
            {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(100));
            }
            other => return other,
        }
    }
}

/// `20261209T143012Z` from a time.
fn stamp(now: u64) -> String {
    mh_core::inbox::utc(UNIX_EPOCH + Duration::from_secs(now)).replace(['-', ':'], "")
}

/// The index beside the hand-backs: one line per file, who and when.
pub const INDEX: &str = "index.tsv";
const INDEX_HEAD: &str = "file\ttime\tagent\ttype\tagent id\tdescription\tfrom\n";

/// Add a line to [`INDEX`] (its header first when the file is new).
fn index_line(dir: &Path, line: &str) {
    let file = dir.join(INDEX);
    let new = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut f| f.write_all(format!("{INDEX_HEAD}{line}\n").as_bytes()));
    if new.is_err() {
        let _ = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
    }
}

/// Write one hand-back: the text alone, to a new file in [`DIR`] named
/// `<time>-<slug of the description, else the agent's name>.md`, and its
/// line in [`INDEX`] (agent, type, agent id, time, where the text came
/// from). Written to a temporary file first and renamed into place, the
/// rename retried while Windows holds the fresh file. Never overwrites a
/// file.
pub fn write(
    project: &Path,
    who: &Who,
    text: &str,
    from: &str,
    now: u64,
) -> Result<PathBuf, String> {
    let dir = project.join(DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let time = mh_core::inbox::utc(UNIX_EPOCH + Duration::from_secs(now));
    let body = format!("{}\n", text.trim_end());
    let label = Some(slug(&who.desc))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| clean(&who.name));
    let base = format!("{}-{label}", stamp(now));
    let tmp = dir.join(format!(".{base}.tmp-{}", std::process::id()));
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(body.as_bytes()))
        .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    for n in 1..1000 {
        let name = if n == 1 {
            format!("{base}.md")
        } else {
            format!("{base}-{n}.md")
        };
        let path = dir.join(&name);
        if path.exists() {
            continue;
        }
        return match rename_retrying(&tmp, &path) {
            Ok(()) => {
                let line = [
                    name.as_str(),
                    &time,
                    &plain(&who.name),
                    &plain(&who.kind),
                    &plain(&who.id),
                    &plain(&who.desc),
                    &plain(from),
                ]
                .join("\t");
                index_line(&dir, &line);
                Ok(path)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(format!("cannot rename into {}: {e}", path.display()))
            }
        };
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!(
        "too many hand-backs named {base} in {}",
        dir.display()
    ))
}

/// The text of a hand-back file (the whole file).
pub fn text_of(file: &Path) -> Option<String> {
    let t = std::fs::read_to_string(file).ok()?;
    Some(t.trim_end().to_string())
}

/// Remove hand-backs past `keep` (oldest first) or older than `days`, and
/// temporary files an hour old.
pub fn prune(project: &Path, keep: u64, days: u64, now: u64) {
    let dir = project.join(DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let age = |p: &Path| -> Option<u64> {
        let m = std::fs::metadata(p).ok()?.modified().ok()?;
        let at = m.duration_since(UNIX_EPOCH).ok()?.as_secs();
        Some(now.saturating_sub(at))
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && name.contains(".tmp-") {
            if age(&p).is_some_and(|a| a > 3600) {
                let _ = std::fs::remove_file(&p);
            }
            continue;
        }
        if name.ends_with(".md") && !name.starts_with('.') {
            files.push(p);
        }
    }
    // Names start with the time, so name order is age order.
    files.sort();
    let over = files.len().saturating_sub(keep as usize);
    let mut removed = false;
    for (i, p) in files.iter().enumerate() {
        if i < over || age(p).is_some_and(|a| a > days * 86_400) {
            removed |= std::fs::remove_file(p).is_ok();
        }
    }
    if removed {
        prune_index(&dir);
    }
}

/// Drop the [`INDEX`] lines whose file is gone (temporary file, renamed
/// into place). A line another hook appends in the same moment can be lost
/// from the index; its file and the lead's line are not.
fn prune_index(dir: &Path) {
    let file = dir.join(INDEX);
    let Ok(text) = std::fs::read_to_string(&file) else {
        return;
    };
    let kept: String = text
        .lines()
        .enumerate()
        .filter(|(i, l)| {
            *i == 0 || {
                let name = l.split('\t').next().unwrap_or("");
                !name.is_empty() && dir.join(name).exists()
            }
        })
        .map(|(_, l)| format!("{l}\n"))
        .collect();
    let tmp = dir.join(format!(".{INDEX}.tmp-{}", std::process::id()));
    if std::fs::write(&tmp, kept).is_ok() && rename_retrying(&tmp, &file).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// "claims by it: 3, 2 with evidence" from the project's Adsertio store:
/// the claims whose `author` is `name`, written since `since` (when known).
/// `None` without a store, or when the store is too large to count cheaply.
pub fn claims_part(cfg: &Config, project: &Path, name: &str, since: Option<u64>) -> Option<String> {
    let spec = cfg.stores.iter().find(|s| s.tool == "adsertio")?;
    let store = crate::stores::locate(project, spec).ok()??;
    let entries: Vec<_> = std::fs::read_dir(store.join("claims"))
        .ok()?
        .flatten()
        .collect();
    if entries.len() > MAX_CLAIM_FILES {
        return None;
    }
    let (mut all, mut backed) = (0, 0);
    for e in entries {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("md") {
            continue;
        }
        if let Some(t) = since {
            let at = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            // A claim is written once and attached to later; older files
            // are not this agent's run.
            if at + 5 < t {
                continue;
            }
        }
        let Some((author, evidence)) = claim_head(&p) else {
            continue;
        };
        if author == name {
            all += 1;
            if evidence {
                backed += 1;
            }
        }
    }
    Some(if all == 0 {
        "claims by it: none".to_string()
    } else {
        format!("claims by it: {all}, {backed} with evidence")
    })
}

/// A claim file's `author`, and whether its `evidence` list is not empty.
fn claim_head(p: &Path) -> Option<(String, bool)> {
    let mut buf = Vec::new();
    std::fs::File::open(p)
        .ok()?
        .take(8192)
        .read_to_end(&mut buf)
        .ok()?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let (mut author, mut evidence) = (None, false);
    for l in lines {
        if l.trim_end() == "---" {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            let v = v.trim();
            match k.trim() {
                "author" => author = Some(v.to_string()),
                "evidence" => {
                    let inner = v.trim_start_matches('[').trim_end_matches(']').trim();
                    evidence = !inner.is_empty();
                }
                _ => {}
            }
        }
    }
    Some((author?, evidence))
}

/// The lead's line for one saved hand-back.
fn news_line(cfg: &Config, project: &Path, who: &Who, file: &Path, since: Option<u64>) -> String {
    let rel = file
        .strip_prefix(project)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/");
    let kind = match (who.kind.is_empty(), who.desc.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!(" ({})", plain(&who.kind)),
        (true, false) => format!(" (\"{}\")", plain(&who.desc)),
        (false, false) => format!(" ({}, \"{}\")", plain(&who.kind), plain(&who.desc)),
    };
    let claims = claims_part(cfg, project, &who.name, since)
        .map(|c| format!("; {c}"))
        .unwrap_or_default();
    format!(
        "- `{}`{kind} handed back; its report is saved at `{rel}`{claims}",
        plain(&who.name)
    )
}

fn marker(state: &Path, session: &str, id: &str) -> PathBuf {
    crate::quiet::session_dir(state, session).join(format!("{}.handback", clean(id)))
}

/// What was saved for an agent: (source, hash, file).
fn read_marker(path: &Path) -> Option<(String, String, PathBuf)> {
    let t = std::fs::read_to_string(path).ok()?;
    let mut f = t.trim_end_matches('\n').splitn(3, '\t');
    Some((
        f.next()?.to_string(),
        f.next()?.to_string(),
        PathBuf::from(f.next()?),
    ))
}

fn write_marker(path: &Path, source: &str, h: &str, file: &Path) {
    let text = format!("{source}\t{h}\t{}\n", file.display());
    if std::fs::write(path, &text).is_err() {
        if let Some(d) = path.parent() {
            if std::fs::create_dir_all(d).is_ok() {
                let _ = std::fs::write(path, &text);
            }
        }
    }
}

/// Where and when a hand-back is kept.
struct At<'a> {
    cfg: &'a Config,
    project: &'a Path,
    state: &'a Path,
    session: &'a str,
    now: u64,
}

/// Save `text` for `who`, unless the same text was saved for it already;
/// tell the lead, prune. `source` is `tool` (PostToolUse) or `stop`.
/// Returns the file, or `None` when nothing was saved.
fn keep(at: &At, who: &Who, text: &str, source: &str, from: &str) -> Option<PathBuf> {
    if text.trim().is_empty() {
        return None;
    }
    let mark = marker(at.state, at.session, &who.id);
    let h = hash(text);
    if read_marker(&mark).is_some_and(|(_, old, _)| old == h) {
        return None;
    }
    let file = match write(at.project, who, text, from, at.now) {
        Ok(f) => f,
        Err(e) => {
            eprintln!(
                "mem-harness: the hand-back of {} was not saved: {e}",
                who.name
            );
            return None;
        }
    };
    write_marker(&mark, source, &h, &file);
    let since = crate::quiet::start_of(at.state, at.session, &who.id);
    let line = news_line(at.cfg, at.project, who, &file, since);
    tell_lead(at.state, at.session, &line);
    let b = &at.cfg.brief;
    prune(at.project, b.handbacks_keep, b.handbacks_days, at.now);
    Some(file)
}

/// PostToolUse: a sub-agent's `SubagentHandback` call carries its report;
/// save it now.
pub fn after_tool(cfg: &Config, project: &Path, state: &Path, v: &Value, now: u64) {
    if !cfg.brief.save_handbacks || v.get("tool_name").and_then(Value::as_str) != Some(TOOL) {
        return;
    }
    let Some(who) = Who::of(v) else { return };
    let session = v.get("session_id").and_then(Value::as_str).unwrap_or("");
    let text = v
        .get("tool_input")
        .and_then(|i| i.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let at = At {
        cfg,
        project,
        state,
        session,
        now,
    };
    keep(&at, &who, text, "tool", "its SubagentHandback report");
}

/// The report in a session record (or its tail), when its last tool call
/// is `SubagentHandback` (which ends its run).
pub fn from_record(tail: &str) -> Option<String> {
    let mut last: Option<(String, Option<String>)> = None;
    for line in tail.lines().filter(|l| l.contains("\"tool_use\"")) {
        let Ok(v) = mh_json::parse(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let items = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array);
        for c in items.into_iter().flatten() {
            if c.get("type").and_then(Value::as_str) == Some("tool_use") {
                let name = c.get("name").and_then(Value::as_str).unwrap_or("");
                let msg = c
                    .get("input")
                    .and_then(|i| i.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                last = Some((name.to_string(), msg));
            }
        }
    }
    match last {
        Some((name, Some(m))) if name == TOOL && !m.trim().is_empty() => Some(m),
        _ => None,
    }
}

/// The last assistant text in a session record (or its tail).
fn last_text(tail: &str) -> Option<String> {
    for line in tail.lines().rev().filter(|l| l.contains("\"assistant\"")) {
        let Ok(v) = mh_json::parse(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let items = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array);
        let text: Vec<&str> = items
            .into_iter()
            .flatten()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|c| c.get("text").and_then(Value::as_str))
            .collect();
        let t = text.join("\n");
        if !t.trim().is_empty() {
            return Some(t);
        }
    }
    None
}

/// What a sub-agent's stop is.
#[derive(Clone, Debug, PartialEq)]
pub enum AtStop {
    /// It stopped to wait on these background tasks of its own; nothing
    /// was saved or told.
    Interim(Vec<String>),
    /// Its last stop: the report, when one was saved or read (what its
    /// lead receives).
    Final(Option<String>),
}

/// SubagentStop: tell an interim stop from the final one; at the final
/// one, save the agent's hand-back when PostToolUse has not, and return
/// the report for the stop check to read in place of the closing text
/// that follows a `SubagentHandback` call. The record's tail is read once.
pub fn at_stop(
    cfg: &Config,
    project: &Path,
    state: &Path,
    v: &Value,
    now: u64,
    run: &crate::background::Runner,
) -> AtStop {
    let Some(who) = Who::of(v) else {
        return AtStop::Final(None);
    };
    let session = v.get("session_id").and_then(Value::as_str).unwrap_or("");
    let mark = marker(state, session, &who.id);
    if cfg.brief.save_handbacks {
        if let Some((source, _, file)) = read_marker(&mark) {
            if source == "tool" {
                return AtStop::Final(text_of(&file));
            }
        }
    }
    let tail = crate::context::record_of(v)
        .and_then(|p| crate::context::tail(&p, crate::context::TAIL_MAX))
        .map(|(t, _)| t)
        .unwrap_or_default();
    let report = from_record(&tail);
    if report.is_none() {
        let live = crate::background::live(cfg, project, v, &tail, now, run);
        if !live.is_empty() {
            return AtStop::Interim(live);
        }
    }
    if !cfg.brief.save_handbacks {
        return AtStop::Final(None);
    }
    let last = v
        .get("last_assistant_message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let (text, from) = if let Some(r) = report {
        (
            r,
            "its SubagentHandback report, read from its session record",
        )
    } else if !last.is_empty() {
        (last, "its final message")
    } else {
        match last_text(&tail) {
            Some(t) => (t, "its final message, read from its session record"),
            None => return AtStop::Final(None),
        }
    };
    let at = At {
        cfg,
        project,
        state,
        session,
        now,
    };
    keep(&at, &who, &text, "stop", from);
    AtStop::Final(Some(text))
}

/// The agent was let stop: forget what was saved for it.
pub fn done(state: &Path, session: &str, id: &str) {
    if session.trim().is_empty() || id.trim().is_empty() {
        return;
    }
    let _ = std::fs::remove_file(marker(state, session.trim(), id.trim()));
}

/// The line the role cards carry when hand-backs are saved.
pub fn card_line() -> String {
    format!(
        "Your final message (or SubagentHandback report) is saved by the harness to `{DIR}/` in the project and reaches your lead even if a file write of yours is refused: put the whole report in it."
    )
}
