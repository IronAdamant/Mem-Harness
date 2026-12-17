//! An agent's context size, read from its own session record, and the
//! harness acting once when it passes the plan and hand-back figures
//! (`templates.plan_tokens`, `templates.handback_tokens`), which it never
//! shows the agent (see [`message`]).
//!
//! Claude Code writes each model reply to the session record as one line
//! per content block; every line repeats the request's `requestId`,
//! `message.model` and `message.usage`. The context a request was sent
//! with is `input_tokens + cache_read_input_tokens +
//! cache_creation_input_tokens` (the prompt, whether read from the cache,
//! written to it, or neither); `output_tokens` is what came back and is not
//! counted. A sub-agent's record is
//! `<main record without .jsonl>/subagents/agent-<agent_id>.jsonl`.

use mh_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The part of a record read on every tool call: the latest reply is
/// near the end, so this is enough unless one tool result was larger.
pub const TAIL: u64 = 256 << 10;
/// The second, larger try when the first read held no reply.
pub const TAIL_MAX: u64 = 4 << 20;

/// One request's token use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    /// `requestId` (else `message.id`): unique per request.
    pub key: String,
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// The entry's `timestamp`, as written.
    pub at: String,
}

impl Usage {
    /// The context the request was sent with.
    pub fn context(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }
}

/// The usage of one record line, when it is a model reply carrying one
/// (Claude Code `assistant` or AGY `PLANNER_RESPONSE`).
pub fn usage_of(line: &str) -> Option<Usage> {
    if !line.contains("\"usage\"") {
        return crate::agy::parse_agy_usage(line);
    }
    let v = mh_json::parse(line).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("assistant") {
        return crate::agy::parse_agy_usage(line);
    }
    let m = v.get("message")?;
    let u = m.get("usage")?;
    let n = |k: &str| u.get(k).and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
    let s = |x: &Value, k: &str| x.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let key = Some(s(&v, "requestId"))
        .filter(|k| !k.is_empty())
        .unwrap_or_else(|| s(m, "id"));
    if key.is_empty() {
        return None;
    }
    Some(Usage {
        key,
        model: s(m, "model"),
        input: n("input_tokens"),
        output: n("output_tokens"),
        cache_read: n("cache_read_input_tokens"),
        cache_write: n("cache_creation_input_tokens"),
        at: s(&v, "timestamp"),
    })
}

/// Every request in `text`, once each (the last line of a request wins),
/// in record order.
pub fn usages(text: &str) -> Vec<Usage> {
    let mut out: Vec<Usage> = Vec::new();
    for u in text.lines().filter_map(usage_of) {
        match out.iter_mut().rev().find(|o| o.key == u.key) {
            Some(slot) => *slot = u,
            None => out.push(u),
        }
    }
    out
}

/// The last `bytes` of a file from a line boundary, and the offset read from.
pub fn tail(path: &Path, bytes: u64) -> Option<(String, u64)> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(bytes);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(bytes).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    Some(if start > 0 {
        (
            text.split_once('\n')
                .map(|(_, r)| r.to_string())
                .unwrap_or_default(),
            start,
        )
    } else {
        (text, 0)
    })
}

/// The latest request's usage in a record, reading only its end.
pub fn latest(path: &Path) -> Option<Usage> {
    for bytes in [TAIL, TAIL_MAX] {
        let (text, start) = tail(path, bytes)?;
        if let Some(u) = text.lines().rev().find_map(usage_of) {
            return Some(u);
        }
        if start == 0 {
            return None;
        }
    }
    None
}

/// The record of the agent a hook's input is about: a sub-agent's own
/// (`agent_transcript_path`, else derived from `transcript_path` and
/// `agent_id`), or the main session's.
pub fn record_of(v: &Value) -> Option<PathBuf> {
    let field = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    if let Some(p) = field("agent_transcript_path") {
        return Some(PathBuf::from(p));
    }
    let main = PathBuf::from(field("transcript_path")?);
    match field("agent_id") {
        None => Some(main),
        Some(id) => {
            let clean: String = id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            let dir = main.with_extension("");
            Some(dir.join("subagents").join(format!("agent-{clean}.jsonl")))
        }
    }
}

/// What passing a figure says, or `None`: `(level, to the agent, to the
/// lead)`. `told` is the highest figure told before (0 none, 1 plan, 2
/// hand-back). No text states a token count, a limit, a share or how far
/// is left: models shown how close they are to a cap make mistakes over
/// it, so the figures are applied from outside. At the plan line the agent
/// hears nothing and a sub-agent's lead hears that it passed it; at the
/// hand-back line a sub-agent is told to hand back now and its lead hears
/// so, and the main session (no one to hand back to) is told to save what
/// must survive and to tell the user a compact or a fresh session is due.
pub fn message(
    context: u64,
    plan: u64,
    handback: u64,
    told: u8,
    main: bool,
) -> Option<(u8, Option<String>, Option<&'static str>)> {
    if context >= handback && told < 2 {
        if main {
            return Some((2, Some("Mem-Harness: this session is long now, and every further turn re-sends all of it: keep the work going, but save what must survive now (decisions, state, what is left) as notes, give long reading and long runs to sub-agents, and tell the user plainly that a compact or a fresh session is due.".to_string()), None));
        }
        return Some((
            2,
            Some("Mem-Harness: hand back now. Write your hand-off (what is done, with commits; what is left; what you decided) and hand back, whatever state the work is in.".to_string()),
            Some("reached its hand-back line and was told to hand back now"),
        ));
    }
    if context >= plan && told < 1 {
        let lead = (!main)
            .then_some("passed its plan line; it will be told to hand back at its hand-back line");
        return Some((1, None, lead));
    }
    None
}

/// What a sub-agent is told once at four fifths of its hand-back line, so
/// that it reaches the line with work that builds and is committed (a
/// field report: builders reached the line with a file of 1,530 lines
/// never compiled). No figure of any kind in it.
pub const NEAR_TEXT: &str = "Mem-Harness: start nothing new; build and commit what you have.";

/// Whether a sub-agent's context is past four fifths of its hand-back
/// line and not yet at the line. The main session has no line of its own
/// to hand back at, so it is never told.
pub fn near(context: u64, handback: u64, main: bool) -> bool {
    !main && context < handback && context.saturating_mul(5) >= handback.saturating_mul(4)
}

/// The marker that [`NEAR_TEXT`] was told to one agent.
pub fn near_file(state: &Path, session: &str, agent: &str) -> PathBuf {
    told_file(state, session, agent).with_extension("near")
}

/// The state file of the figures told to one agent.
pub fn told_file(state: &Path, session: &str, agent: &str) -> PathBuf {
    let clean = |s: &str| -> String {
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
    };
    let who = if agent.is_empty() { "main" } else { agent };
    state.join(format!("{}-{}.ctx", clean(session), clean(who)))
}

/// Read the figure told before (0 when none).
pub fn told(path: &Path) -> u8 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Remember the figure told. Written in place (one byte; no rename).
pub fn set_told(path: &Path, level: u8) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(path, level.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn reply(req: &str, input: u64, read: u64, write: u64, out: u64) -> String {
        format!(
            r#"{{"type":"assistant","requestId":"{req}","timestamp":"2026-11-29T06:28:00Z","message":{{"model":"claude-opus-5-5","id":"m-{req}","content":[],"usage":{{"input_tokens":{input},"cache_creation_input_tokens":{write},"cache_read_input_tokens":{read},"output_tokens":{out}}}}}}}"#
        )
    }

    #[test]
    fn requests_are_counted_once_with_their_last_line() {
        let text = [
            reply("r1", 2, 100, 10, 0),
            r#"{"type":"user","message":{"content":"x"}}"#.to_string(),
            reply("r1", 2, 100, 10, 50),
            reply("r2", 1, 200, 5, 7),
        ]
        .join("\n");
        let u = usages(&text);
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].output, 50);
        assert_eq!(u[1].context(), 206);
        assert_eq!(u[1].model, "claude-opus-5-5");
    }

    #[test]
    fn the_latest_reply_is_found_past_a_large_tool_result() {
        let dir = std::env::temp_dir().join(format!("mh-ctx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("s.jsonl");
        let big = format!(
            r#"{{"type":"user","message":{{"content":"{}"}}}}"#,
            "y".repeat(TAIL as usize + 10)
        );
        std::fs::write(&p, format!("{}\n{big}\n", reply("r9", 3, 300_000, 4, 1))).unwrap();
        assert_eq!(latest(&p).unwrap().context(), 300_007);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Each figure is passed once; no text the agent reads names a number.
    #[test]
    fn each_figure_is_told_once_and_the_hand_back_wins() {
        assert!(message(299_999, 300_000, 350_000, 0, false).is_none());
        let (l, agent, lead) = message(300_000, 300_000, 350_000, 0, false).unwrap();
        assert_eq!((l, agent), (1, None));
        assert!(lead.unwrap().contains("plan line"));
        assert!(message(320_000, 300_000, 350_000, 1, false).is_none());
        let (l, agent, lead) = message(360_000, 300_000, 350_000, 1, false).unwrap();
        assert_eq!(l, 2);
        let agent = agent.unwrap();
        assert!(agent.contains("hand back now"), "{agent}");
        assert!(lead.unwrap().contains("hand-back line"));
        assert_eq!(message(500_000, 300_000, 350_000, 0, false).unwrap().0, 2);
        assert!(message(500_000, 300_000, 350_000, 2, false).is_none());
        for main in [false, true] {
            for (ctx, told) in [(310_000, 0), (360_000, 1)] {
                let (_, agent, _) = message(ctx, 300_000, 350_000, told, main).unwrap();
                let t = agent.unwrap_or_default();
                assert!(
                    !t.chars().any(|c| c.is_ascii_digit()) && !t.contains("token"),
                    "{t}"
                );
            }
        }
    }

    /// Four fifths of the hand-back line, sub-agents only, and the text
    /// carries no figure.
    #[test]
    fn four_fifths_of_the_hand_back_line_is_a_warning_without_figures() {
        assert!(!near(279_999, 350_000, false));
        assert!(near(280_000, 350_000, false));
        assert!(near(349_999, 350_000, false));
        assert!(
            !near(350_000, 350_000, false),
            "the hand-back order is said instead"
        );
        assert!(!near(300_000, 350_000, true));
        assert!(!NEAR_TEXT.chars().any(|c| c.is_ascii_digit()) && !NEAR_TEXT.contains("token"));
        assert!(NEAR_TEXT.contains("start nothing new; build and commit what you have"));
    }

    /// The main session has no one to hand back to: at the hand-back line
    /// it is told to keep the work going, save, and tell the user; at the
    /// plan line nothing, and no lead is told.
    #[test]
    fn the_main_session_is_told_to_save_and_tell_the_user_not_to_hand_back() {
        assert_eq!(
            message(310_000, 300_000, 350_000, 0, true),
            Some((1, None, None))
        );
        let (l, m, lead) = message(360_000, 300_000, 350_000, 1, true).unwrap();
        let m = m.unwrap();
        assert_eq!((l, lead), (2, None));
        assert!(
            m.contains("keep the work going")
                && m.contains("tell the user")
                && !m.contains("and hand back"),
            "{m}"
        );
        assert!(message(360_000, 300_000, 350_000, 2, true).is_none());
    }

    #[test]
    fn a_sub_agent_reads_its_own_record() {
        let v = mh_json::parse(r#"{"transcript_path":"/p/s1.jsonl","agent_id":"a65b"}"#).unwrap();
        assert_eq!(
            record_of(&v).unwrap(),
            PathBuf::from("/p/s1")
                .join("subagents")
                .join("agent-a65b.jsonl")
        );
        let v = mh_json::parse(r#"{"transcript_path":"/p/s1.jsonl"}"#).unwrap();
        assert_eq!(record_of(&v).unwrap(), PathBuf::from("/p/s1.jsonl"));
    }
}
