//! Record files and Libellus's state drifting apart (field report of
//! 2026-12-09: "nothing ties Libellus's state note and board to the
//! project's handoff page, so both were days stale").
//!
//! Libellus sees its own notes: it ages its brief lines and says when its
//! state is older than its newest decision. Only the harness sees both
//! sides: the project's record files (the `brief.save_paths` entries that
//! name one file, such as `HANDOFF.md`) and Libellus's newest state note
//! (`kind: context`) for the main agent. When a record file changed more
//! than [`SLACK`] after that note was written, the main brief says so in
//! one line naming both.
//!
//! Cost at session start: one `stat` per fixed record path, one directory
//! listing of the main agent's notes, and the first bytes of the newest
//! notes, read newest-modified first: a note's file is never older than
//! its `created` time, so the scan stops at the first file older than the
//! newest state note found.

use mh_core::Config;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// How much later than the state note a record file must have changed.
pub const SLACK: u64 = 24 * 3600;
/// Bytes of a note read to find its `kind` and `created`.
const HEAD_BYTES: usize = 2048;
/// Record files named in the line.
const MAX_NAMED: usize = 3;

/// The newest state note found: its id and `created` (Unix seconds).
#[derive(Debug, PartialEq)]
pub struct StateNote {
    pub id: String,
    pub created: u64,
    /// Libellus's order inside one second (absent before Libellus 1.2).
    pub seq: u64,
}

/// A note's frontmatter fields read here.
struct Head {
    kind: String,
    created: String,
    seq: u64,
    /// Libellus 1.9 retired it (`superseded: true`): a later note replaced
    /// it, so it is no longer anyone's current state.
    superseded: bool,
}

fn mtime(p: &Path) -> Option<u64> {
    let m = std::fs::metadata(p).ok()?;
    m.is_file()
        .then(|| m.modified().ok())?
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

/// The `brief.save_paths` entries that name one file inside the project
/// (no `*`, not absolute), with their change times, for those that exist.
pub fn record_files(cfg: &Config, project: &Path) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = cfg
        .brief
        .save_paths
        .iter()
        .filter(|p| !p.contains('*') && !p.contains('?'))
        .filter(|p| !p.starts_with('/') && p.as_bytes().get(1) != Some(&b':'))
        .filter_map(|p| mtime(&project.join(p)).map(|t| (p.clone(), t)))
        .collect();
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// `kind`, `created`, `seq` (0 when absent) and `superseded` from a note's
/// frontmatter (the first lines between `---` markers).
fn head(path: &Path) -> Option<Head> {
    use std::io::Read;
    let mut buf = vec![0; HEAD_BYTES];
    let mut f = std::fs::File::open(path).ok()?;
    let n = f.read(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let (mut kind, mut created, mut seq, mut superseded) = (None, None, 0, false);
    for l in lines {
        if l.trim() == "---" {
            break;
        }
        if let Some(v) = l.strip_prefix("kind:") {
            kind = Some(v.trim().to_string());
        } else if let Some(v) = l.strip_prefix("created:") {
            created = Some(v.trim().to_string());
        } else if let Some(v) = l.strip_prefix("seq:") {
            seq = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = l.strip_prefix("superseded:") {
            superseded = v.trim() == "true";
        }
    }
    Some(Head {
        kind: kind?,
        created: created?,
        seq,
        superseded,
    })
}

/// Every `.md` file under `dir` (notes may sit in sub-folders), with its
/// change time.
fn note_files(dir: &Path, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            note_files(&p, out);
        } else if ft.is_file() && p.extension().is_some_and(|x| x == "md") {
            if let Some(t) = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            {
                out.push((p, t.as_secs()));
            }
        }
    }
}

/// The newest state note (`kind: context`, by `created`, then `seq`, as
/// Libellus orders them) of `agent` in the Libellus store `store`. None
/// when that note was retired (`superseded: true`, Libellus 1.9): a later
/// note replaced it, so the agent has no current state, and an older state
/// note is never shown in its place (as Libellus's own brief does).
pub fn newest_state(store: &Path, agent: &str) -> Option<StateNote> {
    let notes = store.join("agents").join(agent).join("notes");
    let mut files = Vec::new();
    note_files(&notes, &mut files);
    files.sort_by_key(|f| std::cmp::Reverse(f.1));
    let mut best: Option<(StateNote, bool)> = None;
    for (path, modified) in files {
        // A file older than the best note's `created` cannot hold a newer
        // note (allow a few seconds for clocks that disagree).
        if best.as_ref().is_some_and(|b| modified + 5 < b.0.created) {
            break;
        }
        let Some(h) = head(&path) else {
            continue;
        };
        let Some(created) = mh_core::inbox::parse_utc(&h.created) else {
            continue;
        };
        let seq = h.seq;
        if h.kind != "context"
            || best
                .as_ref()
                .is_some_and(|b| (b.0.created, b.0.seq) >= (created, seq))
        {
            continue;
        }
        let id = path
            .strip_prefix(&notes)
            .unwrap_or(&path)
            .with_extension("")
            .to_string_lossy()
            .replace('\\', "/");
        best = Some((StateNote { id, created, seq }, h.superseded));
    }
    best.filter(|b| !b.1).map(|b| b.0)
}

/// `3d`, `5h`, `40m`.
fn span(secs: u64) -> String {
    match secs {
        s if s >= 2 * 86_400 => format!("{}d", s / 86_400),
        s if s >= 3600 => format!("{}h", s / 3600),
        s => format!("{}m", s / 60),
    }
}

/// The line for the main brief, from the record files and the state note.
pub fn line_for(records: &[(String, u64)], state: &StateNote, agent: &str) -> Option<String> {
    let mut later: Vec<&(String, u64)> = records
        .iter()
        .filter(|(_, t)| *t > state.created + SLACK)
        .collect();
    if later.is_empty() {
        return None;
    }
    later.sort_by_key(|r| std::cmp::Reverse(r.1));
    let newest = later[0].1;
    let names: Vec<&str> = later
        .iter()
        .take(MAX_NAMED)
        .map(|(p, _)| p.as_str())
        .collect();
    let more = later.len().saturating_sub(MAX_NAMED);
    let tail = if more > 0 {
        format!(" (+{more} more)")
    } else {
        String::new()
    };
    Some(format!(
        "- {}{tail} changed {} after Libellus's newest state note for {agent} (`{}`, written {}): the state may be stale. Read the record and write a fresh state note (libellus_note kind=context).",
        names.join(", "),
        span(newest - state.created),
        state.id,
        mh_core::inbox::utc(UNIX_EPOCH + std::time::Duration::from_secs(state.created)),
    ))
}

/// The line for `cfg.main_agent`'s brief in `project`, when a record file
/// changed more than [`SLACK`] after Libellus's newest state note.
pub fn line(cfg: &Config, project: &Path) -> Option<String> {
    let records = record_files(cfg, project);
    if records.is_empty() {
        return None;
    }
    let spec = cfg.stores.iter().find(|s| s.tool == "libellus")?;
    let store = crate::stores::locate(project, spec).ok().flatten()?;
    let state = newest_state(&store, &cfg.main_agent)?;
    line_for(&records, &state, &cfg.main_agent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn set_mtime(p: &Path, secs: u64) {
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .unwrap();
    }

    fn note(dir: &Path, id: &str, kind: &str, created: u64) {
        let p = dir.join(format!("{id}.md"));
        let when = mh_core::inbox::utc(UNIX_EPOCH + Duration::from_secs(created));
        std::fs::write(
            &p,
            format!("---\nkind: {kind}\nstatus: resolved\nsummary: s\nagent: main\ncreated: {when}\n---\n\nbody\n"),
        )
        .unwrap();
        set_mtime(&p, created);
    }

    #[test]
    fn the_newest_state_note_is_found_and_the_scan_stops_early() {
        let dir = std::env::temp_dir().join(format!("mh-drift-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let notes = dir.join(".libellus/agents/main/notes");
        std::fs::create_dir_all(notes.join("sub")).unwrap();
        let day = 86_400;
        let t0 = 1_800_000_000;
        note(&notes, "old-state", "context", t0);
        note(&notes.join("sub"), "state-b", "context", t0 + 2 * day);
        note(&notes, "a-decision", "decision", t0 + 3 * day);
        // Older than the best state note: never read (it would win if it
        // were, since its created is later than its file time).
        note(&notes, "unreadable", "context", t0 + 5 * day);
        set_mtime(&notes.join("unreadable.md"), t0 + day);
        std::fs::write(notes.join("junk.md"), "not a note").unwrap();
        set_mtime(&notes.join("junk.md"), t0 + 4 * day);
        let s = newest_state(&dir.join(".libellus"), "main").unwrap();
        assert_eq!(
            s,
            StateNote {
                id: "sub/state-b".into(),
                created: t0 + 2 * day,
                seq: 0,
            }
        );
        assert_eq!(newest_state(&dir.join(".libellus"), "other"), None);
        // Two state notes in the same second: the higher `seq` is newer,
        // as Libellus orders them (seen in a real store).
        let same = dir.join(".libellus/agents/two/notes");
        std::fs::create_dir_all(&same).unwrap();
        for (id, seq) in [("later", 9), ("earlier", 7)] {
            let when = mh_core::inbox::utc(UNIX_EPOCH + Duration::from_secs(t0));
            let p = same.join(format!("{id}.md"));
            std::fs::write(
                &p,
                format!("---\nkind: context\ncreated: {when}\nseq: {seq}\n---\n"),
            )
            .unwrap();
            set_mtime(&p, t0);
        }
        assert_eq!(
            newest_state(&dir.join(".libellus"), "two").unwrap().id,
            "later"
        );

        // HANDOFF.md changed three days after it: one line naming both.
        let cfg = Config::builtin();
        std::fs::write(dir.join("HANDOFF.md"), "x").unwrap();
        set_mtime(&dir.join("HANDOFF.md"), t0 + 5 * day);
        std::fs::write(dir.join("ROADMAP.md"), "x").unwrap();
        set_mtime(&dir.join("ROADMAP.md"), t0 + 2 * day + 3600);
        let said = line(&cfg, &dir).unwrap();
        let when = mh_core::inbox::utc(UNIX_EPOCH + Duration::from_secs(t0 + 2 * day));
        assert_eq!(
            said,
            format!("- HANDOFF.md changed 3d after Libellus's newest state note for main (`sub/state-b`, written {when}): the state may be stale. Read the record and write a fresh state note (libellus_note kind=context).")
        );
        // Within a day: nothing.
        set_mtime(&dir.join("HANDOFF.md"), t0 + 2 * day + 3600);
        assert_eq!(line(&cfg, &dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Libellus 1.9: a note that retires the newest state (`supersedes`)
    /// leaves the agent with no current state; the older state it had
    /// retired before is never shown in its place, and no drift line is
    /// written against a state nobody holds. The frontmatter is the one the
    /// Libellus 1.9.0 build writes.
    #[test]
    fn a_retired_newest_state_is_no_current_state() {
        let dir = std::env::temp_dir().join(format!("mh-drift-retired-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let notes = dir.join(".libellus/agents/main/notes");
        std::fs::create_dir_all(&notes).unwrap();
        let t0 = 1_800_000_000;
        let retired = |id: &str, created: u64, seq: u64, by: &str| {
            let p = notes.join(format!("{id}.md"));
            let when = mh_core::inbox::utc(UNIX_EPOCH + Duration::from_secs(created));
            std::fs::write(
                &p,
                format!("---\nkind: context\nstatus: resolved\nsummary: s\nagent: main\ncreated: {when}\nseq: {seq}\nsuperseded: true\nstamp: sha256-c1:ab\n---\n\nOutcome: SUPERSEDED: by {by}\n"),
            )
            .unwrap();
            set_mtime(&p, created + 60);
        };
        retired("state-one", t0, 1, "state-two");
        retired("state-two", t0 + 10, 2, "f1");
        note(&notes, "f1", "finding", t0 + 20);
        assert_eq!(newest_state(&dir.join(".libellus"), "main"), None);
        let cfg = Config::builtin();
        std::fs::write(dir.join("HANDOFF.md"), "x").unwrap();
        set_mtime(&dir.join("HANDOFF.md"), t0 + 5 * 86_400);
        assert_eq!(line(&cfg, &dir), None);
        // A fresh state after them is current again.
        note(&notes, "state-three", "context", t0 + 30);
        assert_eq!(
            newest_state(&dir.join(".libellus"), "main").unwrap().id,
            "state-three"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn several_records_are_named_newest_first() {
        let state = StateNote {
            id: "s".into(),
            created: 1000,
            seq: 0,
        };
        let r = |p: &str, t: u64| (p.to_string(), t);
        let recs = [
            r("A.md", 1000 + SLACK + 7200),
            r("B.md", 1000 + SLACK + 3 * 86_400),
            r("C.md", 1000 + SLACK + 60),
            r("D.md", 1000 + SLACK + 61),
            r("E.md", 1000),
        ];
        let l = line_for(&recs, &state, "lead").unwrap();
        assert!(
            l.starts_with("- B.md, A.md, D.md (+1 more) changed 4d after Libellus's newest state note for lead"),
            "{l}"
        );
    }

    /// The cost at session start on a real project: `MH_DRIFT_PROJECT`
    /// names it (the measure in the CHANGELOG).
    #[test]
    #[ignore = "times the check on the project MH_DRIFT_PROJECT names"]
    fn cost_on_a_real_project() {
        let project = std::path::PathBuf::from(std::env::var("MH_DRIFT_PROJECT").unwrap());
        let cfg = Config::builtin();
        let t = std::time::Instant::now();
        let n = 20;
        let mut said = None;
        for _ in 0..n {
            said = line(&cfg, &project);
        }
        println!("{:?} per check; {said:?}", t.elapsed() / n);
    }
}
