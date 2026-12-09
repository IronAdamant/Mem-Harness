//! The harness's own files for a project, and the job inbox.
//!
//! A backend's long call may answer early with a `job_id` (contract C6).
//! The proxy then waits on that job itself and, when it ends, writes one
//! small record here, so the next hook can tell the agent even though
//! nobody asked. Records live in `<data base>/<project id>/_harness/inbox/`
//! ([`dir`]), one JSON file per job ([`Record`]). The hooks print and
//! remove them ([`take`]); a failed job comes first.

use crate::storage::{self, Kind};
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The harness's own folder for project `root`: `_harness` under the
/// project's data folder (a backend name cannot start with `_`, so no
/// backend's store is ever here).
pub fn harness_dir(root: &Path) -> Option<PathBuf> {
    storage::store_dir(Kind::Data, root, "_harness")
}

/// The file in a harness folder holding Setup lines for the next session
/// start's brief (one per line).
pub const SETUP_NOTES: &str = "setup-notes";

/// Keep a line for the next session start's `## Setup` section: written by
/// whichever harness process did the work first (a hook or the MCP
/// server), said once by the next brief at session start.
pub fn add_setup_note(harness: &Path, line: &str) -> Result<(), String> {
    use std::io::Write;
    let line = line.replace(['\n', '\r'], " ");
    std::fs::create_dir_all(harness)
        .map_err(|e| format!("cannot create {}: {e}", harness.display()))?;
    let file = harness.join(SETUP_NOTES);
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))
}

/// The Setup lines [`add_setup_note`] kept, removed as they are read: the
/// file is renamed first, so two readers never both print a line.
pub fn take_setup_notes(harness: &Path) -> Vec<String> {
    let taken = harness.join(format!(
        "{SETUP_NOTES}.{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    if std::fs::rename(harness.join(SETUP_NOTES), &taken).is_err() {
        return Vec::new();
    }
    let text = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    let mut out: Vec<String> = Vec::new();
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !out.iter().any(|o| o == l) {
            out.push(l.to_string());
        }
    }
    out
}

/// The inbox folder inside a harness folder.
pub fn dir(harness: &Path) -> PathBuf {
    harness.join("inbox")
}

/// One finished (or lost) job.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// The backend's name (`probatio`).
    pub backend: String,
    pub job_id: String,
    /// The exposed tool whose reply carried the job (`probatio_mutate_diff`).
    pub tool: String,
    /// The job's last status: `completed`, `failed`, `cancelled`,
    /// `not_found`, or the harness's own `lost` (the backend stopped or
    /// restarted before the job ended, or the session ended first) and
    /// `unknown` (still running when the harness stopped watching).
    pub status: String,
    /// One line from the job's own answer, or the harness's reason.
    pub summary: String,
    /// True for `failed`, `not_found` and `lost`: printed first.
    pub failed: bool,
    /// The exposed name of the call that reads the full result.
    pub status_tool: String,
    /// UTC, `YYYY-MM-DDTHH:MM:SSZ`.
    pub started_at: String,
    pub ended_at: String,
}

/// Is `status` one the record marks as failed?
pub fn is_failure(status: &str) -> bool {
    matches!(status, "failed" | "not_found" | "lost")
}

impl Record {
    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            ("backend", Value::str(self.backend.clone())),
            ("job_id", Value::str(self.job_id.clone())),
            ("tool", Value::str(self.tool.clone())),
            ("status", Value::str(self.status.clone())),
            ("failed", Value::Bool(self.failed)),
            ("summary", Value::str(self.summary.clone())),
            ("status_tool", Value::str(self.status_tool.clone())),
            ("started_at", Value::str(self.started_at.clone())),
            ("ended_at", Value::str(self.ended_at.clone())),
        ])
    }

    pub fn from_value(v: &Value) -> Option<Record> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let status = s("status")?;
        Some(Record {
            backend: s("backend")?,
            job_id: s("job_id")?,
            tool: s("tool").unwrap_or_default(),
            failed: v
                .get("failed")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| is_failure(&status)),
            status,
            summary: s("summary").unwrap_or_default(),
            status_tool: s("status_tool").unwrap_or_default(),
            started_at: s("started_at").unwrap_or_default(),
            ended_at: s("ended_at").unwrap_or_default(),
        })
    }

    /// One line for a hook to print, for example
    /// `probatio job j-7 FAILED: baseline tests fail (probatio_job_status job_id="j-7" for the rest)`.
    pub fn line(&self) -> String {
        let state = if self.failed {
            self.status.to_uppercase()
        } else {
            self.status.clone()
        };
        let mut out = format!("{} job {} {state}", self.backend, self.job_id);
        if !self.tool.is_empty() {
            out.push_str(&format!(" (from {})", self.tool));
        }
        if !self.summary.is_empty() {
            out.push_str(&format!(": {}", self.summary));
        }
        if !self.status_tool.is_empty() && self.status != "lost" {
            out.push_str(&format!(
                "; the result: {} job_id={:?} waitSeconds=0",
                self.status_tool, self.job_id
            ));
        }
        out
    }
}

/// The file a job's record is kept in: backend, a cleaned job id, and a
/// hash of the raw id (two ids that clean alike stay apart).
pub fn file_name(backend: &str, job_id: &str) -> String {
    let clean: String = job_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let mut h: u32 = 0x811c_9dc5;
    for b in job_id.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{backend}-{clean}-{h:08x}.json")
}

/// Write a record into the inbox folder `dir`, creating it.
pub fn write(dir: &Path, rec: &Record) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let path = dir.join(file_name(&rec.backend, &rec.job_id));
    std::fs::write(&path, rec.to_value().to_json() + "\n")
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

/// Remove a job's record, if there is one (the agent read the result itself).
pub fn remove(dir: &Path, backend: &str, job_id: &str) {
    let _ = std::fs::remove_file(dir.join(file_name(backend, job_id)));
}

/// Every record in `dir` with its file: failed ones first, then by end time.
/// A file that does not parse (being written) is skipped.
pub fn read(dir: &Path) -> Vec<(PathBuf, Record)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, Record)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            let v = mh_json::parse(text.trim()).ok()?;
            Some((p, Record::from_value(&v)?))
        })
        .collect();
    out.sort_by(|a, b| {
        b.1.failed
            .cmp(&a.1.failed)
            .then_with(|| a.1.ended_at.cmp(&b.1.ended_at))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// [`read`], then remove each file read: what a hook prints once. Only the
/// records whose file this call removed are returned, so two hooks running
/// at once (two sessions in one project) never both print one job.
pub fn take(dir: &Path) -> Vec<Record> {
    claim(read(dir))
}

/// Remove each record's file and keep the records whose removal this call
/// made (another process that removed one first prints it instead).
pub fn claim(found: Vec<(PathBuf, Record)>) -> Vec<Record> {
    found
        .into_iter()
        .filter_map(|(p, r)| std::fs::remove_file(p).ok().map(|_| r))
        .collect()
}

/// Now, in UTC, as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_now() -> String {
    utc(SystemTime::now())
}

/// A time in UTC as `YYYY-MM-DDTHH:MM:SSZ` (times before 1970 print as 1970).
pub fn utc(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days to a civil date (H. Hinnant's algorithm), for days >= 0.
    let z = days as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// Unix seconds of a `YYYY-MM-DDTHH:MM:SSZ` time (as [`utc`] writes, and
/// as Libellus and Adsertio stamp `created`); `None` for any other shape or
/// a time before 1970.
pub fn parse_utc(s: &str) -> Option<u64> {
    let b = s.trim().as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[19] != b'Z' {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |from: usize, to: usize| -> Option<i64> {
        let t = std::str::from_utf8(&b[from..to]).ok()?;
        t.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| t.parse().ok())?
    };
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hh, mm, ss) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    // A civil date to days (H. Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + hh * 3600 + mm * 60 + ss;
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn utc_times_read_back() {
        for secs in [0u64, 86_399, 951_782_400, 1_795_933_680, 4_102_444_800] {
            let t = utc(UNIX_EPOCH + Duration::from_secs(secs));
            assert_eq!(parse_utc(&t), Some(secs), "{t}");
        }
        for bad in [
            "",
            "2026-12-09",
            "2026-12-09 10:00:00Z",
            "2026-13-01T00:00:00Z",
            "2026-12-09T10:00:00",
            "+026-12-09T10:00:00Z",
        ] {
            assert_eq!(parse_utc(bad), None, "{bad}");
        }
    }

    #[test]
    fn utc_dates() {
        assert_eq!(utc(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let t = UNIX_EPOCH + Duration::from_secs(1_795_933_680);
        assert_eq!(utc(t), "2026-11-29T06:28:00Z");
        let leap = UNIX_EPOCH + Duration::from_secs(951_782_400);
        assert_eq!(utc(leap), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn records_round_trip_failed_first_and_take_clears() {
        let dir = std::env::temp_dir().join(format!("mh-inbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let rec = |job: &str, status: &str, end: &str| Record {
            backend: "probatio".into(),
            job_id: job.into(),
            tool: "probatio_mutate_diff".into(),
            status: status.into(),
            summary: format!("{status} summary"),
            failed: is_failure(status),
            status_tool: "probatio_job_status".into(),
            started_at: "2026-11-29T06:00:00Z".into(),
            ended_at: end.into(),
        };
        write(&dir, &rec("a", "completed", "2026-11-29T06:01:00Z")).unwrap();
        write(&dir, &rec("b/c", "failed", "2026-11-29T06:02:00Z")).unwrap();
        write(&dir, &rec("d", "completed", "2026-11-29T06:00:30Z")).unwrap();
        std::fs::write(dir.join("half.json"), "{\"backend\":").unwrap();
        let got: Vec<String> = read(&dir).into_iter().map(|(_, r)| r.job_id).collect();
        assert_eq!(got, ["b/c", "d", "a"]);
        assert!(read(&dir)[0].1.line().contains("FAILED"));
        remove(&dir, "probatio", "d");
        let taken = take(&dir);
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0], rec("b/c", "failed", "2026-11-29T06:02:00Z"));
        assert!(read(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two hooks read the same records at once: the one whose removal
    /// fails (the other removed the file first) prints nothing.
    #[test]
    fn a_record_another_hook_took_is_not_printed_twice() {
        let dir = std::env::temp_dir().join(format!("mh-inbox-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for job in ["x", "y"] {
            let r = Record {
                backend: "chisel".into(),
                job_id: job.into(),
                tool: String::new(),
                status: "completed".into(),
                summary: String::new(),
                failed: false,
                status_tool: String::new(),
                started_at: String::new(),
                ended_at: String::new(),
            };
            write(&dir, &r).unwrap();
        }
        let first = read(&dir);
        let second = read(&dir);
        assert_eq!(claim(first).len(), 2);
        assert!(claim(second).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_notes_are_said_once() {
        let h = std::env::temp_dir().join(format!("mh-setup-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        assert!(take_setup_notes(&h).is_empty());
        add_setup_note(&h, "- one").unwrap();
        add_setup_note(&h, "- two\nlines").unwrap();
        add_setup_note(&h, "- one").unwrap();
        assert_eq!(take_setup_notes(&h), ["- one", "- two lines"]);
        assert!(take_setup_notes(&h).is_empty());
        let _ = std::fs::remove_dir_all(&h);
    }
}
