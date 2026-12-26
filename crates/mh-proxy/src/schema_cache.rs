//! Disk-backed MCP tool schema cache enabling `<5 ms`, 0-spawn `tools/list`
//! when backend binaries and disable/visibility settings have not changed.
//!
//! Cache key is a SHA-256 digest of:
//! `(canonical_binary_path, mtime_secs, byte_size, harness_version, disable_env_hash)`.
//! Any binary upgrade, rebuild, or `disable_env`/`only_tools`/`hide_tools` change
//! automatically invalidates the cached schema and triggers a fresh `tools/list`
//! on next backend invocation.

use mh_core::velum::crypto::sha256_hex;
use mh_core::{project, BackendSpec, Config};
use mh_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const CACHE_SCHEMA_VERSION: &str = "1";
static TMP_NONCE: AtomicU64 = AtomicU64::new(0);

/// Default disk cache directory (`$MEM_HARNESS_CACHE_DIR/schema-cache`,
/// else `$MEM_HARNESS_HOME/schema-cache`, else `~/.mem-harness/schema-cache`).
pub fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MEM_HARNESS_CACHE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("schema-cache"));
    }
    if let Some(home) = mh_core::storage::harness_home() {
        return Some(home.join("schema-cache"));
    }
    project::home().map(|h| h.join(".mem-harness").join("schema-cache"))
}

/// Compute `(resolved_binary_path, cache_key_sha256)` for `spec`.
///
/// Returns `None` when the backend binary is not installed on `PATH`,
/// `~/.mem-harness/bin`, or `~/.cargo/bin`.
pub fn compute_key(
    cfg: &Config,
    spec: &BackendSpec,
    project_root: Option<&Path>,
) -> Option<(PathBuf, String)> {
    let neutral = std::env::temp_dir().join("mem-harness-schema-probe");
    let cwd = project_root.unwrap_or(neutral.as_path());
    let binary = project::find_command(&spec.command, cwd)?;
    let meta = std::fs::metadata(&binary).ok()?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());

    let disable_env_hash = compute_disable_env_hash(cfg, spec, cwd);
    let key_material = format!(
        "v{CACHE_SCHEMA_VERSION}\0{}\0{}\0{mtime}\0{size}\0{}\0{disable_env_hash}",
        env!("CARGO_PKG_VERSION"),
        binary.to_string_lossy(),
        spec.name
    );
    Some((binary, sha256_hex(key_material.as_bytes())))
}

/// Deterministic SHA-256 digest of all settings that affect which tools a
/// backend exposes (`args`, `strip_prefix`, `disable_env`, `only_tools`,
/// `hide_tools`, and backend environment variables excluding per-project storage paths).
pub fn compute_disable_env_hash(cfg: &Config, spec: &BackendSpec, project_root: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    parts.push(format!("strip={}", spec.strip_prefix));
    parts.push(format!("args={}", spec.args.join("\x1f")));
    let mut disabled = cfg.disabled_in(&spec.name);
    disabled.sort();
    parts.push(format!("disabled={}", disabled.join(",")));
    let mut only = spec.only_tools.clone();
    only.sort();
    parts.push(format!("only={}", only.join(",")));
    let mut hide = spec.hide_tools.clone();
    hide.sort();
    parts.push(format!("hide={}", hide.join(",")));

    let storage_keys: HashSet<String> = cfg
        .storage_env(project_root)
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    let (_, env) = cfg.launch(spec, project_root);
    let mut env_pairs: Vec<String> = env
        .into_iter()
        .filter(|(k, _)| {
            // Exclude all per-project storage env overrides (`*_DIR`, `*_STORAGE_DIR`,
            // `TRAMMEL_DB_PATH` / `*_PATH`, and any configured `storage.env`) so the
            // schema cache is 100% reusable across every repository on the workstation.
            !storage_keys.contains(k)
                && !k.ends_with("_DIR")
                && !k.ends_with("_STORAGE_DIR")
                && !k.ends_with("_PATH")
                && !k.ends_with("_FILE")
        })
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    env_pairs.sort();
    parts.push(format!("env={}", env_pairs.join("\x1f")));
    sha256_hex(parts.join("\n").as_bytes())
}

fn cache_file(cache_dir: &Path, backend: &str, key_hash: &str) -> PathBuf {
    let safe: String = backend
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let short = &key_hash[..key_hash.len().min(16)];
    cache_dir.join(format!("{safe}-{short}.json"))
}

/// Load cached tool definitions for `backend` if `key_hash` matches exactly.
pub fn load(cache_dir: &Path, backend: &str, key_hash: &str) -> Option<Vec<Value>> {
    let path = cache_file(cache_dir, backend, key_hash);
    let raw = std::fs::read_to_string(&path).ok()?;
    let v = mh_json::parse(raw.trim()).ok()?;
    if v.get("key").and_then(Value::as_str) != Some(key_hash) {
        return None;
    }
    if v.get("backend").and_then(Value::as_str) != Some(backend) {
        return None;
    }
    let tools = v.get("tools")?.as_array()?.clone();
    Some(tools)
}

/// Persist `tools` to disk under `cache_dir` using write-temp + rename with
/// direct-write fallback for Windows AV lock tolerance.
pub fn save(
    cache_dir: &Path,
    backend: &str,
    binary: &Path,
    key_hash: &str,
    tools: &[Value],
) -> Result<(), String> {
    std::fs::create_dir_all(cache_dir).map_err(|e| {
        format!(
            "cannot create schema cache dir {}: {e}",
            cache_dir.display()
        )
    })?;
    let payload = Value::obj(vec![
        ("schema_version", Value::str(CACHE_SCHEMA_VERSION)),
        ("backend", Value::str(backend)),
        ("key", Value::str(key_hash)),
        ("binary", Value::str(binary.to_string_lossy())),
        ("tools", Value::Array(tools.to_vec())),
    ])
    .to_json()
        + "\n";
    let dst = cache_file(cache_dir, backend, key_hash);
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = dst.with_extension(format!("tmp-{}-{nonce}-{nanos}", std::process::id()));
    std::fs::write(&tmp, &payload)
        .map_err(|e| format!("cannot write schema cache temp {}: {e}", tmp.display()))?;
    if std::fs::rename(&tmp, &dst).is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(&dst, &payload)
            .map_err(|e| format!("cannot write schema cache {}: {e}", dst.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_cache_and_invalidates_on_binary_or_disable_change() {
        let base = std::env::temp_dir().join(format!("mh-scache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cache_dir = base.join("cache");
        let fake_bin = base.join(if cfg!(windows) {
            "fake-tool.exe"
        } else {
            "fake-tool"
        });
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(&fake_bin, b"v1-binary").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut cfg = Config::builtin();
        cfg.backends.retain(|b| b.name == "stele");
        cfg.backends[0].command = fake_bin.to_string_lossy().into_owned();

        let (bin1, key1) = compute_key(&cfg, &cfg.backends[0], Some(&base)).expect("found");
        assert_eq!(bin1, fake_bin);
        assert!(load(&cache_dir, "stele", &key1).is_none());

        let tool = mh_json::parse(r#"{"name":"search","description":"search code"}"#).unwrap();
        save(
            &cache_dir,
            "stele",
            &bin1,
            &key1,
            std::slice::from_ref(&tool),
        )
        .unwrap();
        let hit = load(&cache_dir, "stele", &key1).expect("cache hit");
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].get("name").and_then(Value::as_str), Some("search"));

        // Modifying binary size invalidates key.
        std::fs::write(&fake_bin, b"v2-longer-binary-bytes").unwrap();
        let (_, key2) = compute_key(&cfg, &cfg.backends[0], Some(&base)).expect("found");
        assert_ne!(key1, key2);
        assert!(load(&cache_dir, "stele", &key2).is_none());

        // Changing hide_tools invalidates key.
        cfg.backends[0].hide_tools.push("search".into());
        let (_, key3) = compute_key(&cfg, &cfg.backends[0], Some(&base)).expect("found");
        assert_ne!(key2, key3);

        // Missing binary returns None.
        cfg.backends[0].command = base
            .join("definitely-missing-bin")
            .to_string_lossy()
            .into_owned();
        assert!(compute_key(&cfg, &cfg.backends[0], Some(&base)).is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn mh_p2_1_cross_repo_key_excludes_trammel_db_path_and_concurrent_saves_succeed() {
        let base = std::env::temp_dir().join(format!("mh-scache-p21-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo1 = base.join("repo-alpha");
        let repo2 = base.join("repo-beta");
        let cache_dir = base.join("cache");
        let fake_bin = base.join(if cfg!(windows) {
            "fake-bin.exe"
        } else {
            "fake-bin"
        });
        std::fs::create_dir_all(&repo1).unwrap();
        std::fs::create_dir_all(&repo2).unwrap();
        std::fs::write(&fake_bin, b"v1-cross-repo-bin").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut cfg = Config::builtin();
        for b in &mut cfg.backends {
            if matches!(b.name.as_str(), "stele" | "trammel") {
                b.command = fake_bin.to_string_lossy().into_owned();
            }
        }
        // Verify TRAMMEL_DB_PATH actually differs between repo1 and repo2,
        // yet compute_key produces identical cross-repo cache keys.
        let env1 = cfg.storage_env(&repo1);
        let env2 = cfg.storage_env(&repo2);
        let t1 = env1.iter().find(|(k, _)| k == "TRAMMEL_DB_PATH");
        let t2 = env2.iter().find(|(k, _)| k == "TRAMMEL_DB_PATH");
        if let (Some((_, p1)), Some((_, p2))) = (t1, t2) {
            assert_ne!(p1, p2, "storage paths must differ across repos");
        }
        for name in ["stele", "trammel"] {
            let spec = cfg.backend(name).unwrap();
            let (_, k1) = compute_key(&cfg, spec, Some(&repo1)).expect("key1");
            let (_, k2) = compute_key(&cfg, spec, Some(&repo2)).expect("key2");
            assert_eq!(
                k1, k2,
                "MH-P2-1: {name} schema cache key must match across different repos"
            );
        }

        // Concurrent saves to the same cache key from 8 threads use unique temp names.
        let spec = cfg.backend("stele").unwrap();
        let (bin, key) = compute_key(&cfg, spec, Some(&repo1)).unwrap();
        let tool = mh_json::parse(r#"{"name":"search","description":"search"}"#).unwrap();
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let cd = cache_dir.clone();
                    let b = bin.clone();
                    let k = key.clone();
                    let t = tool.clone();
                    s.spawn(move || save(&cd, "stele", &b, &k, &[t]))
                })
                .collect();
            for h in handles {
                h.join()
                    .unwrap()
                    .expect("concurrent cache save must succeed");
            }
        });
        assert!(load(&cache_dir, "stele", &key).is_some());

        let _ = std::fs::remove_dir_all(&base);
    }
}
