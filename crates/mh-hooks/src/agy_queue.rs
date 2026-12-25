//! Append-only JSONL queue for Antigravity (AGY) deferred hook messages (`MH2-10`).
//!
//! Replaces read-modify-write JSON array rewrites with atomic `O_APPEND` JSONL
//! writes and atomic temp-rename drains so concurrent hook processes never lose
//! updates, and scopes empty `conversationId` queues by canonical project hash.

use mh_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn clean_key(project: &Path, session: &str) -> String {
    let trimmed = session.trim();
    if trimmed.is_empty() {
        let canon = mh_core::project::canonical(project).unwrap_or_else(|_| project.to_path_buf());
        let mut norm = canon.to_string_lossy().replace('\\', "/");
        if cfg!(any(windows, target_os = "macos")) {
            norm = norm.to_ascii_lowercase();
        }
        return format!("default-{:016x}", fnv1a(norm.as_bytes()));
    }
    trimmed
        .chars()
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

pub(super) fn queue_file(state: &Path, project: &Path, session: &str) -> PathBuf {
    state.join(format!("agy-queue-{}.jsonl", clean_key(project, session)))
}

fn is_transient_win_lock(e: &std::io::Error) -> bool {
    cfg!(windows)
        && (e.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(e.raw_os_error(), Some(5 | 32 | 33)))
}

pub(super) fn enqueue(state: &Path, project: &Path, session: &str, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let path = queue_file(state, project, session);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let line = format!("{}\n", Value::str(text).to_json());
    let until = Instant::now() + Duration::from_millis(800);
    let mut wait = Duration::from_millis(2);
    loop {
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(line.as_bytes()))
        {
            Ok(()) => return,
            Err(e) if is_transient_win_lock(&e) && Instant::now() + wait < until => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(30));
            }
            Err(_) => return,
        }
    }
}

pub(super) fn drain_queue(state: &Path, project: &Path, session: &str) -> Vec<String> {
    let path = queue_file(state, project, session);
    if !path.exists() {
        return Vec::new();
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let taken = path.with_extension(format!("taken-{}-{nanos}.jsonl", std::process::id()));
    let until = Instant::now() + Duration::from_millis(800);
    let mut wait = Duration::from_millis(2);
    loop {
        match std::fs::rename(&path, &taken) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) if is_transient_win_lock(&e) && Instant::now() + wait < until => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_millis(30));
            }
            Err(_) => return Vec::new(),
        }
    }
    let raw = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    let mut out = Vec::new();
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Ok(Value::Str(s)) = mh_json::parse(line) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}
