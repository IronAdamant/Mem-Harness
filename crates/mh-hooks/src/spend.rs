//! Spend fed from the host's session records (contract C10).
//!
//! At Stop and SubagentStop the hook reads the requests written to the
//! agent's own session record since the last feed (a byte cursor per
//! session and agent, kept beside the stop check's snapshots), and sends
//! one line per request to `libellus spend --stdin`: the agent's harness
//! name, the model, the four token counts, the context size, the
//! request's id as `key` and its time. Libellus ignores a key it already
//! holds, so a line sent twice is harmless; the cursor only keeps the work
//! small. Nothing is sent where the project has no Libellus store (the
//! harness never creates one by feeding), and a Libellus too old for
//! `--stdin` refuses the lines and is skipped (`doctor` says so).

use crate::context::{usage_of, Usage};
use crate::CmdOut;
use mh_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Runs `libellus spend --stdin`: (lines, working directory, time limit).
pub type Feed<'a> = dyn Fn(&str, &Path, Duration) -> Result<CmdOut, String> + Sync + 'a;

/// The most of a record read in one feed (the first feed of a long session).
pub const MAX_READ: u64 = 16 << 20;

/// The cursor file of one agent's feed.
pub fn cursor_file(state: &Path, session: &str, agent: &str) -> PathBuf {
    let ctx = crate::context::told_file(state, session, agent);
    ctx.with_extension("spend")
}

/// Complete lines of `path` from byte `from` (a cursor past the end, as
/// after the record was replaced, starts again from 0), and the offset
/// just after the last complete line read.
pub fn read_from(path: &Path, from: u64) -> Option<(String, u64)> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let from = if from > len { 0 } else { from };
    let start = from.max(len.saturating_sub(MAX_READ));
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    f.take(MAX_READ).read_to_end(&mut buf).ok()?;
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    buf.truncate(end);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > from {
        // Started mid-record: drop the partial first line.
        text = text
            .split_once('\n')
            .map(|(_, r)| r.to_string())
            .unwrap_or_default();
    }
    Some((text, start + end as u64))
}

/// `2026-11-29T06:28:00.123Z` -> `2026-11-29T06:28:00Z`; `None` otherwise.
fn second_time(t: &str) -> Option<String> {
    let b = t.as_bytes();
    let ok = b.len() >= 19
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[..19]
            .iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 4 | 7 | 10 | 13 | 16) || c.is_ascii_digit());
    ok.then(|| format!("{}Z", &t[..19]))
}

/// A key Libellus takes: 1 to 128 visible characters, no quote or backslash.
fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= 128
        && k.bytes()
            .all(|c| c.is_ascii_graphic() && c != b'"' && c != b'\\')
}

/// One `libellus spend --stdin` line for a request.
pub fn line(agent: &str, u: &Usage) -> Option<String> {
    if !valid_key(&u.key) {
        return None;
    }
    let num = |n: u64| Value::Num(n.to_string());
    let mut v = Value::obj(vec![
        ("agent", Value::str(agent)),
        ("task", Value::str("session")),
        ("tokens_in", num(u.input)),
        ("tokens_out", num(u.output)),
        ("cache_read", num(u.cache_read)),
        ("cache_write", num(u.cache_write)),
        ("context", num(u.context())),
        ("key", Value::str(u.key.clone())),
    ]);
    if !u.model.is_empty() {
        v.set("model", Value::str(u.model.clone()));
    }
    if let Some(at) = second_time(&u.at) {
        v.set("at", Value::str(at));
    }
    Some(v.to_json())
}

/// The lines for every request in `text`, once each.
pub fn lines(agent: &str, text: &str) -> Vec<String> {
    let mut seen: Vec<Usage> = Vec::new();
    for u in text.lines().filter_map(usage_of) {
        match seen.iter_mut().rev().find(|s| s.key == u.key) {
            Some(slot) => *slot = u,
            None => seen.push(u),
        }
    }
    seen.iter().filter_map(|u| line(agent, u)).collect()
}

/// Feed one agent's new requests. Returns how many lines were sent (0
/// when there was nothing new). The cursor moves on when Libellus
/// answered at all (a refusal will not change by retrying), and stays
/// when it could not be run, so the next stop sends them again.
pub fn feed(
    record: &Path,
    cursor: &Path,
    agent: &str,
    project: &Path,
    timeout: Duration,
    run: &Feed,
) -> usize {
    let from = std::fs::read_to_string(cursor)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let Some((text, next)) = read_from(record, from) else {
        return 0;
    };
    let out = lines(agent, &text);
    let save = || {
        if let Some(d) = cursor.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(cursor, next.to_string());
    };
    if out.is_empty() {
        save();
        return 0;
    }
    let input = out.join("\n") + "\n";
    match run(&input, project, timeout) {
        Ok(_) => {
            save();
            out.len()
        }
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn reply(req: &str, read: u64, at: &str) -> String {
        format!(
            r#"{{"type":"assistant","requestId":"{req}","timestamp":"{at}","message":{{"model":"claude-opus-5-5","id":"m","content":[],"usage":{{"input_tokens":2,"cache_creation_input_tokens":8,"cache_read_input_tokens":{read},"output_tokens":5}}}}}}"#
        )
    }

    #[test]
    fn new_requests_are_fed_once_with_the_libellus_fields() {
        let dir = std::env::temp_dir().join(format!("mh-spend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let rec = dir.join("s.jsonl");
        let cur = cursor_file(&dir.join("state"), "s", "");
        std::fs::write(
            &rec,
            format!(
                "{}\n{}\n{}\n",
                reply("r1", 100, "2026-11-29T06:28:00.123Z"),
                reply("r1", 100, "2026-11-29T06:28:00.123Z"),
                reply("r2", 200, "bad time")
            ),
        )
        .unwrap();
        let sent = Mutex::new(Vec::<String>::new());
        let run = |input: &str, _: &Path, _: Duration| -> Result<CmdOut, String> {
            sent.lock().unwrap().push(input.to_string());
            Ok(CmdOut {
                code: Some(0),
                stdout: "{}".into(),
                stderr: String::new(),
            })
        };
        let t = Duration::from_secs(1);
        assert_eq!(feed(&rec, &cur, "main", &dir, t, &run), 2);
        let first = sent.lock().unwrap()[0].clone();
        assert_eq!(
            first.lines().next().unwrap(),
            r#"{"agent":"main","task":"session","tokens_in":2,"tokens_out":5,"cache_read":100,"cache_write":8,"context":110,"key":"r1","model":"claude-opus-5-5","at":"2026-11-29T06:28:00Z"}"#
        );
        assert!(!first.lines().nth(1).unwrap().contains("\"at\""));
        // Nothing new: nothing sent.
        assert_eq!(feed(&rec, &cur, "main", &dir, t, &run), 0);
        assert_eq!(sent.lock().unwrap().len(), 1);
        // A half-written line waits for the next feed.
        let mut f = std::fs::OpenOptions::new().append(true).open(&rec).unwrap();
        std::io::Write::write_all(&mut f, reply("r3", 300, "x").as_bytes()).unwrap();
        assert_eq!(feed(&rec, &cur, "main", &dir, t, &run), 0);
        std::io::Write::write_all(&mut f, b"\n").unwrap();
        assert_eq!(feed(&rec, &cur, "main", &dir, t, &run), 1);
        // Libellus could not run: the cursor stays for the next stop.
        std::io::Write::write_all(&mut f, (reply("r4", 1, "x") + "\n").as_bytes()).unwrap();
        let down = |_: &str, _: &Path, _: Duration| -> Result<CmdOut, String> {
            Err("libellus not found".into())
        };
        assert_eq!(feed(&rec, &cur, "main", &dir, t, &down), 0);
        assert_eq!(feed(&rec, &cur, "main", &dir, t, &run), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_libellus_refuses_are_left_out() {
        let u = Usage {
            key: "a\"b".into(),
            ..Default::default()
        };
        assert!(line("main", &u).is_none());
        assert_eq!(
            second_time("2026-11-29T06:28:00Z").unwrap(),
            "2026-11-29T06:28:00Z"
        );
        assert!(second_time("2026-11-29 06:28").is_none());
    }
}
