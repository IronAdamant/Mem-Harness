//! 2-Phase Atomic Stage 4 `KEEP` Curation Barrier helpers (Idea 1.12).
//!
//! - Phase 2 `HEAD` match check: verifies `expected_commit_sha == git rev-parse HEAD`
//!   before Phase 2 curators mutate memory stores, indexes, or global plugins.
//! - Global plugin SHA-256 parity verification: compares every file in a source
//!   plugin bundle directory against the installed global plugin directory using
//!   embedded `Velum` SHA-256 (`mh_core::velum::crypto::sha256_hex`).

use crate::brief::Runner;
use mh_core::velum::crypto::sha256_hex;
use mh_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Verify that `project`'s current `git rev-parse HEAD` matches `expected_sha`
/// before Phase 2 curation begins.
pub fn verify_phase2_head_match(
    project: &Path,
    expected_sha: &str,
    run: &Runner<'_>,
) -> Result<String, String> {
    let want = expected_sha.trim();
    if want.len() < 7 || !want.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "2-Phase KEEP Barrier: invalid expected commit SHA {expected_sha:?}"
        ));
    }
    let out = run(
        "git",
        &["--no-optional-locks", "rev-parse", "HEAD"],
        project,
        Duration::from_secs(5),
    )?;
    if out.code != Some(0) {
        return Err(format!(
            "2-Phase KEEP Barrier: cannot read git HEAD ({})",
            out.stderr.trim()
        ));
    }
    let actual = out.stdout.trim().to_string();
    let matches = if want.len() == actual.len() {
        actual.eq_ignore_ascii_case(want)
    } else {
        actual
            .to_ascii_lowercase()
            .starts_with(&want.to_ascii_lowercase())
    };
    if !matches {
        return Err(format!(
            "2-Phase KEEP Barrier BLOCKED: expected HEAD {want} before Phase 2 curation, found {actual}; Phase 1 commit did not land."
        ));
    }
    Ok(actual)
}

/// SHA-256 parity comparison between a source plugin bundle and an installed copy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParityReport {
    pub ok: bool,
    pub checked: usize,
    pub missing: Vec<String>,
    pub extra: Vec<String>,
    pub mismatched: Vec<String>,
}

impl ParityReport {
    pub fn to_value(&self) -> Value {
        let arr = |v: &[String]| Value::Array(v.iter().cloned().map(Value::str).collect());
        Value::obj(vec![
            ("ok", Value::Bool(self.ok)),
            ("checked", Value::int(self.checked as i64)),
            ("missing", arr(&self.missing)),
            ("extra", arr(&self.extra)),
            ("mismatched", arr(&self.mismatched)),
        ])
    }
}

fn collect_hashes(
    root: &Path,
    cur: &Path,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(cur).map_err(|e| format!("cannot read {}: {e}", cur.display()))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_hashes(root, &p, out)?;
        } else if p.is_file() {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let bytes =
                std::fs::read(&p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
            out.insert(rel, sha256_hex(&bytes));
        }
    }
    Ok(())
}

/// Compare SHA-256 digests of every file in `source_dir` against `installed_dir`.
pub fn verify_plugin_sha256_parity(
    source_dir: &Path,
    installed_dir: &Path,
) -> Result<ParityReport, String> {
    let mut src_map = BTreeMap::new();
    let mut dst_map = BTreeMap::new();
    collect_hashes(source_dir, source_dir, &mut src_map)?;
    collect_hashes(installed_dir, installed_dir, &mut dst_map)?;

    let mut report = ParityReport {
        ok: true,
        checked: src_map.len(),
        ..ParityReport::default()
    };
    for (rel, src_hash) in &src_map {
        match dst_map.get(rel) {
            None => report.missing.push(rel.clone()),
            Some(dst_hash) if dst_hash != src_hash => report.mismatched.push(rel.clone()),
            Some(_) => {}
        }
    }
    for rel in dst_map.keys() {
        if !src_map.contains_key(rel) {
            report.extra.push(rel.clone());
        }
    }
    report.ok =
        report.missing.is_empty() && report.extra.is_empty() && report.mismatched.is_empty();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CmdOut;

    #[test]
    fn head_match_and_plugin_sha256_parity_fail_closed_on_drift() {
        let run = |_: &str, _: &[&str], _: &Path, _: Duration| {
            Ok(CmdOut {
                code: Some(0),
                stdout: "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2\n".into(),
                stderr: String::new(),
            })
        };
        assert!(verify_phase2_head_match(Path::new("."), "a1b2c3d4e5", &run).is_ok());
        assert!(verify_phase2_head_match(Path::new("."), "deadbeef00", &run).is_err());

        let base = std::env::temp_dir().join(format!("mh-barrier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(src.join("rules")).unwrap();
        std::fs::create_dir_all(dst.join("rules")).unwrap();
        std::fs::write(src.join("plugin.json"), "{\"v\":1}\n").unwrap();
        std::fs::write(dst.join("plugin.json"), "{\"v\":1}\n").unwrap();
        std::fs::write(src.join("rules/AGENTS.md"), "# rules\n").unwrap();
        std::fs::write(dst.join("rules/AGENTS.md"), "# rules\n").unwrap();

        let ok = verify_plugin_sha256_parity(&src, &dst).unwrap();
        assert!(ok.ok && ok.checked == 2, "{ok:?}");

        std::fs::write(dst.join("rules/AGENTS.md"), "# tampered\n").unwrap();
        let bad = verify_plugin_sha256_parity(&src, &dst).unwrap();
        assert!(
            !bad.ok && bad.mismatched == vec!["rules/AGENTS.md"],
            "{bad:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }
}
