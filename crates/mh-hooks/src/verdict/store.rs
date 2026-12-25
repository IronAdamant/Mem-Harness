//! On-disk persistence for per-diff verdicts, person waivers, and news lines.

use super::git::{head_of, path_key, same_path};
use super::{Ctx, Diff, Verdict, Waiver, DIR};
use crate::brief::Runner;
use mh_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

pub(crate) const VERDICTS: &str = "verdicts";
pub(crate) const WAIVERS: &str = "waivers";
pub(crate) const NEWS: &str = "news";
pub(crate) const REPOS: &str = "gate-repos";
/// Old single-file global gate state: removed on sight (Round 6 mh-gate item 1).
const LEGACY_GATE_FILE: &str = ".mechanical-gates.json";
/// A void waiver is kept this long for `gate status`, then removed.
const WAIVER_KEEP_S: u64 = 30 * 86_400;

/// Drop the pre-Round-6 single global gate file if present so stale global red
/// states never survive across diffs or sessions.
pub fn drop_legacy_gate_file(harness: &Path) {
    let legacy = harness.join(LEGACY_GATE_FILE);
    if legacy.exists() {
        let _ = std::fs::remove_file(&legacy);
    }
}

/// The gate folder for the repository whose main checkout is `main`.
pub fn store_dir(harness: Option<&Path>, project: &Path, main: &Path) -> Option<PathBuf> {
    match harness {
        Some(h) if same_path(project, main) => Some(h.join(DIR)),
        _ => mh_core::inbox::harness_dir(main).map(|h| h.join(DIR)),
    }
}

pub(crate) fn append_line(file: &Path, line: &str) {
    use std::io::Write;
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let line = line.replace(['\n', '\r'], " ");
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
}

fn fnv(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub(crate) fn verdict_file(store: &Path, d: &Diff) -> PathBuf {
    let key = format!("{}|{}|{}", path_key(&d.worktree), d.base, d.head);
    store
        .join(VERDICTS)
        .join(format!("{:016x}.json", fnv(&key)))
}

pub(crate) fn waiver_file(store: &Path, base: &str, head: &str) -> PathBuf {
    store
        .join(WAIVERS)
        .join(format!("{:016x}.json", fnv(&format!("{base}|{head}"))))
}

pub(crate) fn waiver_file_for_diff(store: &Path, d: &Diff) -> PathBuf {
    if d.base == d.head {
        let key = format!("{}|{}|{}", path_key(&d.worktree), d.base, d.head);
        store.join(WAIVERS).join(format!("{:016x}.json", fnv(&key)))
    } else {
        waiver_file(store, &d.base, &d.head)
    }
}

/// True when waiver `w` covers diff `d`: committed ranges (`base != head`)
/// match by commit ids; uncommitted ranges (`base == head`) match only the
/// same worktree so waiving one lane never waives a sibling worktree.
pub(crate) fn waiver_matches(w: &Waiver, d: &Diff) -> bool {
    w.diff.base == d.base
        && w.diff.head == d.head
        && (d.base != d.head || same_path(&w.diff.worktree, &d.worktree))
}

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

pub(crate) fn write_whole(file: &Path, body: &str) -> Result<(), String> {
    let dir = file.parent().ok_or("no folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = dir.join(format!(".tmp-{}-{nanos}", std::process::id()));
    std::fs::write(&tmp, body).map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
    rename_retrying(&tmp, file).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot write {}: {e}", file.display())
    })
}

pub(crate) fn read_dir_json(dir: &Path) -> Vec<(PathBuf, Value)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, Value)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let v = mh_json::parse(std::fs::read_to_string(&p).ok()?.trim()).ok()?;
            Some((p, v))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Every verdict on disk in `store`, void ones included.
pub fn verdicts(store: &Path) -> Vec<Verdict> {
    read_dir_json(&store.join(VERDICTS))
        .iter()
        .filter_map(|(_, v)| Verdict::from_value(v))
        .collect()
}

/// Every waiver on disk in `store`.
pub fn waivers(store: &Path) -> Vec<Waiver> {
    read_dir_json(&store.join(WAIVERS))
        .iter()
        .filter_map(|(_, v)| Waiver::from_value(v))
        .collect()
}

/// The waiver for exactly these two commits, if a person gave one.
pub fn waiver_for(store: &Path, base: &str, head: &str) -> Option<Waiver> {
    let text = std::fs::read_to_string(waiver_file(store, base, head)).ok()?;
    let w = Waiver::from_value(&mh_json::parse(text.trim()).ok()?)?;
    (w.diff.base == base && w.diff.head == head).then_some(w)
}

/// The waiver for `diff`, scoping uncommitted (`base == head`) waivers strictly
/// to the same worktree.
pub fn waiver_for_diff(store: &Path, diff: &Diff) -> Option<Waiver> {
    let text = std::fs::read_to_string(waiver_file_for_diff(store, diff)).ok()?;
    let w = Waiver::from_value(&mh_json::parse(text.trim()).ok()?)?;
    waiver_matches(&w, diff).then_some(w)
}

pub(crate) fn save_verdict(store: &Path, v: &Verdict) -> bool {
    write_whole(
        &verdict_file(store, &v.diff),
        &(v.to_value().to_json() + "\n"),
    )
    .is_ok()
}

pub(crate) fn stands(run: &Runner, d: &Diff, heads: &mut BTreeMap<String, Option<String>>) -> bool {
    let head = heads
        .entry(path_key(&d.worktree))
        .or_insert_with(|| {
            if d.worktree.is_dir() {
                head_of(run, &d.worktree)
            } else {
                None
            }
        })
        .clone();
    head.as_deref() == Some(d.head.as_str())
}

pub(crate) fn prune(ctx: &Ctx, store: &Path) {
    let mut heads = BTreeMap::new();
    for (file, v) in read_dir_json(&store.join(VERDICTS)) {
        let keep = Verdict::from_value(&v).is_some_and(|x| stands(ctx.run, &x.diff, &mut heads));
        if !keep {
            let _ = std::fs::remove_file(file);
        }
    }
    for (file, v) in read_dir_json(&store.join(WAIVERS)) {
        let keep = Waiver::from_value(&v).is_some_and(|w| {
            stands(ctx.run, &w.diff, &mut heads) || ctx.now.saturating_sub(w.at) < WAIVER_KEEP_S
        });
        if !keep {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// Whether `file` is one of the gate's own records: inside a `gate` folder
/// of a harness folder, under the harness's data folder or the given
/// harness folder.
pub fn is_record_path(file: &Path, harness: Option<&Path>) -> bool {
    let norm = |p: &Path| -> String {
        let resolved =
            crate::memory::canonicalize_existing_ancestor(p).unwrap_or_else(|| p.to_path_buf());
        let mut parts: Vec<String> = Vec::new();
        let s = resolved.to_string_lossy().replace('\\', "/");
        let s = s
            .strip_prefix("//?/UNC/")
            .map(|r| format!("//{r}"))
            .or_else(|| s.strip_prefix("//?/").map(str::to_string))
            .unwrap_or(s);
        for part in s.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                x => parts.push(
                    mh_core::config::normalize_match_path(x)
                        .trim_matches('/')
                        .to_string(),
                ),
            }
        }
        let joined = parts.join("/");
        if cfg!(any(windows, target_os = "macos")) {
            joined.to_lowercase()
        } else {
            joined
        }
    };
    let f = norm(file);
    let inside = |root: &Path, needle: &str| {
        let r = norm(root);
        !r.is_empty()
            && f.strip_prefix(&r)
                .is_some_and(|rest| format!("{rest}/").contains(needle))
    };
    harness.is_some_and(|h| inside(h, &format!("/{DIR}/")))
        || mh_core::storage::base(mh_core::storage::Kind::Data)
            .is_some_and(|b| inside(&b, &format!("/_harness/{DIR}/")))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn is_record_path_matches_across_symlinked_roots_and_missing_files() {
        let base = std::env::temp_dir().join(format!("mh-gate-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let real_root = base.join("real_data");
        let link_root = base.join("link_data");
        std::fs::create_dir_all(&real_root).unwrap();
        std::os::unix::fs::symlink(&real_root, &link_root).unwrap();

        let canonical_harness = mh_core::project::canonical(&real_root)
            .unwrap()
            .join("_harness");
        let linked_harness = link_root.join("_harness");

        // Canonical file vs symlinked harness root (missing leaf file).
        assert!(is_record_path(
            &canonical_harness.join("gate").join("verdict.json"),
            Some(&linked_harness),
        ));
        // Symlinked file vs canonical harness root (missing leaf file).
        assert!(is_record_path(
            &linked_harness.join("gate").join("verdict.json"),
            Some(&canonical_harness),
        ));
        // Non-gate path stays allowed.
        assert!(!is_record_path(
            &linked_harness.join("other").join("verdict.json"),
            Some(&canonical_harness),
        ));
        let _ = std::fs::remove_dir_all(&base);
    }
}
