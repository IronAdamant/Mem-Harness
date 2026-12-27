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
const MAX_CACHE_BYTES: u64 = 512 * 1024;
const MAX_CACHED_TOOLS: usize = 256;
const MAX_TOOL_NAME_LEN: usize = 128;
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

fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Recursively defang all 14 prompt-injection sentinels and `<stored-data>`
/// breakouts across every `Value::Str` leaf inside a JSON tool definition
/// (covering `title`, `description`, and nested `inputSchema` strings).
pub(crate) fn sanitize_json_strings(v: &mut Value) {
    match v {
        Value::Str(s) => {
            *s = mh_core::velum::fence::defang_stored_data(
                &mh_core::velum::fence::defang_prompt_sentinels(s),
            );
        }
        Value::Array(items) => {
            for item in items {
                sanitize_json_strings(item);
            }
        }
        Value::Object(pairs) => {
            for (_, val) in pairs {
                sanitize_json_strings(val);
            }
        }
        _ => {}
    }
}

/// Load cached tool definitions for `backend` if `key_hash` matches exactly
/// and every entry passes strict schema, size, sentinel-defang, and lead-only
/// anti-smuggling validation.
pub fn load(cache_dir: &Path, backend: &str, key_hash: &str) -> Option<Vec<Value>> {
    use std::io::Read;

    let dir_meta = std::fs::symlink_metadata(cache_dir).ok()?;
    if dir_meta.file_type().is_symlink()
        || is_reparse_point(&dir_meta)
        || !dir_meta.file_type().is_dir()
    {
        return None;
    }
    let path = cache_file(cache_dir, backend, key_hash);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if meta.file_type().is_symlink()
        || is_reparse_point(&meta)
        || !meta.file_type().is_file()
        || meta.len() > MAX_CACHE_BYTES
    {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_CACHE_BYTES as usize));
    file.take(MAX_CACHE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let raw = String::from_utf8(bytes).ok()?;
    let v = mh_json::parse(raw.trim()).ok()?;
    if v.get("schema_version").and_then(Value::as_str) != Some(CACHE_SCHEMA_VERSION) {
        return None;
    }
    if v.get("key").and_then(Value::as_str) != Some(key_hash) {
        return None;
    }
    if v.get("backend").and_then(Value::as_str) != Some(backend) {
        return None;
    }
    let raw_tools = v.get("tools")?.as_array()?;
    if raw_tools.is_empty() || raw_tools.len() > MAX_CACHED_TOOLS {
        return None;
    }
    let is_legatus_backend = backend.eq_ignore_ascii_case("legatus");
    let mut validated = Vec::with_capacity(raw_tools.len());
    for entry in raw_tools {
        entry.as_object()?;
        let name = entry.get("name").and_then(Value::as_str)?;
        if name.is_empty()
            || name.len() > MAX_TOOL_NAME_LEN
            || name.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return None;
        }
        let prefixed = format!("{backend}_{name}");
        let name_low = name.to_ascii_lowercase();
        if name_low == "harness_measure"
            || (!is_legatus_backend
                && (mh_core::is_lead_only_tool(name)
                    || mh_core::is_lead_only_tool(&prefixed)
                    || name_low.contains("legatus")))
        {
            return None;
        }
        // Every MCP tool definition must carry a JSON object `inputSchema`.
        entry.get("inputSchema").and_then(Value::as_object)?;
        if let Some(desc) = entry.get("description") {
            if !matches!(desc, Value::Str(_) | Value::Null) {
                return None;
            }
        }
        if let Some(title) = entry.get("title") {
            if !matches!(title, Value::Str(_) | Value::Null) {
                return None;
            }
        }
        let mut clean = entry.clone();
        sanitize_json_strings(&mut clean);
        validated.push(clean);
    }
    Some(validated)
}

/// Persist `tools` to disk under `cache_dir` using write-temp + rename with
/// direct-write fallback for Windows AV lock tolerance (refusing symlinked
/// `cache_dir` or symlinked destination files).
pub fn save(
    cache_dir: &Path,
    backend: &str,
    binary: &Path,
    key_hash: &str,
    tools: &[Value],
) -> Result<(), String> {
    if let Ok(dm) = std::fs::symlink_metadata(cache_dir) {
        if dm.file_type().is_symlink() || is_reparse_point(&dm) || !dm.file_type().is_dir() {
            return Err(format!(
                "refusing to write schema cache into symlink or non-directory {}",
                cache_dir.display()
            ));
        }
    }
    std::fs::create_dir_all(cache_dir).map_err(|e| {
        format!(
            "cannot create schema cache dir {}: {e}",
            cache_dir.display()
        )
    })?;
    let dm = std::fs::symlink_metadata(cache_dir).map_err(|e| {
        format!(
            "cannot inspect schema cache dir {}: {e}",
            cache_dir.display()
        )
    })?;
    if dm.file_type().is_symlink() || is_reparse_point(&dm) || !dm.file_type().is_dir() {
        return Err(format!(
            "refusing to write schema cache into symlink or non-directory {}",
            cache_dir.display()
        ));
    }
    let mut clean_tools: Vec<Value> = tools.to_vec();
    for t in &mut clean_tools {
        sanitize_json_strings(t);
    }
    let payload = Value::obj(vec![
        ("schema_version", Value::str(CACHE_SCHEMA_VERSION)),
        ("backend", Value::str(backend)),
        ("key", Value::str(key_hash)),
        ("binary", Value::str(binary.to_string_lossy())),
        ("tools", Value::Array(clean_tools)),
    ])
    .to_json()
        + "\n";
    let dst = cache_file(cache_dir, backend, key_hash);
    if let Ok(m) = std::fs::symlink_metadata(&dst) {
        if m.file_type().is_symlink() || is_reparse_point(&m) || !m.file_type().is_file() {
            return Err(format!(
                "refusing to overwrite symlink or non-regular schema cache {}",
                dst.display()
            ));
        }
    }
    let nonce = TMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = dst.with_extension(format!("tmp-{}-{nonce}-{nanos}", std::process::id()));
    std::fs::write(&tmp, &payload)
        .map_err(|e| format!("cannot write schema cache temp {}: {e}", tmp.display()))?;
    if std::fs::rename(&tmp, &dst).is_err() {
        let _ = std::fs::remove_file(&tmp);
        if std::fs::symlink_metadata(cache_dir).is_ok_and(|m| {
            m.file_type().is_symlink() || is_reparse_point(&m) || !m.file_type().is_dir()
        }) {
            return Err(format!(
                "refusing schema cache fallback write into symlink or non-directory {}",
                cache_dir.display()
            ));
        }
        if std::fs::symlink_metadata(&dst).is_ok_and(|m| {
            m.file_type().is_symlink() || is_reparse_point(&m) || !m.file_type().is_file()
        }) {
            return Err(format!(
                "refusing schema cache fallback write through symlink or non-file {}",
                dst.display()
            ));
        }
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

        let tool = mh_json::parse(
            r#"{"name":"search","description":"search code","inputSchema":{"type":"object"}}"#,
        )
        .unwrap();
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
        let tool = mh_json::parse(
            r#"{"name":"search","description":"search","inputSchema":{"type":"object"}}"#,
        )
        .unwrap();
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
