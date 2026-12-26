//! Dynamic per-call `project_root` routing, `$HOME` refusal, schema-aware
//! argument forwarding, and lazy multi-repo/worktree backend pooling (Bug 1).
//!
//! Instead of freezing the proxy to its startup CWD, every tool call may pass
//! `project_root` (while `$HOME` override via `allow_home_root` stays strictly
//! operator-controlled through `MEM_HARNESS_ALLOW_HOME_ROOT=1` or CLI
//! `--allow-home-root`, never MCP tool arguments). When a call targets a
//! different git repository or worktree than the proxy's initial project,
//! [`DynamicPool`] lazily spawns and caches a scoped backend process for that
//! `(canonical_root, backend_name)` pair and reaps idle instances after
//! `idle_reap_s`.

use mh_backend::{Backend, EventSink};
use mh_core::{project, Config};
use mh_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Resolved routing target for a single MCP tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallRoute {
    pub project_root: Option<PathBuf>,
    pub allow_home_root: bool,
    pub explicit_root: bool,
}

/// Validate an explicit MCP `project_root` / `worktree_root`:
/// - Enforces [`project::validate_project_root`] (rejects nonexistent dirs,
///   Windows drive-relative `C:foo`, OS system dirs lexically & after
///   canonicalizing NTFS junctions/traversals, `$HOME`, fs roots, device/ADS).
/// - Restricts dynamic cross-repo MCP switches to valid existing git
///   repositories, the server's initial `default_project` (or inside it), or
///   operator-configured `MEM_HARNESS_WORKSPACE_ROOTS` (`C1-RT-6`, `C1-CB-2`).
pub fn validate_mcp_root(
    raw: &str,
    default_project: Option<&Path>,
    allow_home_root: bool,
) -> Result<PathBuf, String> {
    let validated =
        project::validate_project_root(Path::new(raw), allow_home_root).map_err(|e| {
            e.replace(
                "(pass allow_home_root: true to override)",
                "(set operator env MEM_HARNESS_ALLOW_HOME_ROOT=1 or pass --allow-home-root)",
            )
        })?;
    let in_default = default_project
        .is_some_and(|base| mh_core::root_guard::is_same_or_within(&validated, base));
    let in_workspace = mh_core::root_guard::allowed_workspace_roots()
        .iter()
        .any(|w| mh_core::root_guard::is_same_or_within(&validated, w));
    if !in_default && !in_workspace && !project::has_git_marker(&validated) {
        return Err(format!(
            "refusing external non-git directory '{}' as project_root; MCP dynamic project_root must be a git repository, the initial project root, or configured in MEM_HARNESS_WORKSPACE_ROOTS",
            validated.display()
        ));
    }
    Ok(validated)
}

/// Extract and validate `project_root` for a tool call.
///
/// Hard-refuses `$HOME`, filesystem roots, OS system directories, nonexistent
/// directories, drive-relative paths, and arbitrary external non-git directories.
/// `allow_home_root` is strictly operator-controlled via server env
/// (`MEM_HARNESS_ALLOW_HOME_ROOT=1`) or CLI flag — NEVER overridable via MCP
/// tool arguments (`C1-RT-6`).
pub fn resolve_call_route(
    args: &Value,
    default_project: Option<&Path>,
    default_allow_home: bool,
) -> Result<CallRoute, String> {
    if !default_allow_home {
        let llm_override = args
            .get("allow_home_root")
            .or_else(|| args.get("allowHomeRoot"))
            .and_then(Value::as_bool)
            == Some(true);
        if llm_override {
            return Err(
                "allow_home_root cannot be enabled via MCP tool arguments; set operator env MEM_HARNESS_ALLOW_HOME_ROOT=1 or CLI --allow-home-root"
                    .to_string(),
            );
        }
    }
    let allow_home_root = default_allow_home;

    if let Some(raw_val) = args
        .get("project_root")
        .or_else(|| args.get("projectRoot"))
        .filter(|v| !v.is_null())
    {
        let raw = raw_val
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "invalid project_root: must be a non-empty path string".to_string())?;
        let validated = validate_mcp_root(raw, default_project, allow_home_root)?;
        return Ok(CallRoute {
            project_root: Some(validated),
            allow_home_root,
            explicit_root: true,
        });
    }

    if let Some(def) = default_project {
        if !allow_home_root && project::is_refused_root(def) {
            return Err(format!(
                "refusing home/filesystem/system root '{}' as project_root; pass an explicit `project_root` inside a git repository",
                def.display()
            ));
        }
        return Ok(CallRoute {
            project_root: Some(def.to_path_buf()),
            allow_home_root,
            explicit_root: false,
        });
    }

    Ok(CallRoute {
        project_root: None,
        allow_home_root,
        explicit_root: false,
    })
}

/// [`resolve_call_route`] enforcing that a concrete non-`$HOME` project root
/// exists whenever `require_project_root` is true (e.g. when `mem-harness mcp`
/// was launched from `$HOME` with `project: None`).
pub fn resolve_required_route(
    args: &Value,
    default_project: Option<&Path>,
    default_allow_home: bool,
    require_project_root: bool,
) -> Result<CallRoute, String> {
    let mut route = resolve_call_route(args, default_project, default_allow_home)?;
    if route.project_root.is_none() && require_project_root {
        if route.allow_home_root {
            let cwd = std::env::current_dir()
                .map_err(|e| format!("cannot read current directory: {e}"))?;
            let validated = project::validate_project_root(&cwd, true)?;
            route.project_root = Some(validated);
        } else {
            return Err(
                "refusing call without project_root: server started from $HOME or outside a repository; pass an explicit `project_root` inside a git repository".into(),
            );
        }
    }
    Ok(route)
}

/// Strip LLM-supplied `allow_home_root` / `allowHomeRoot` unconditionally when
/// operator override is off (`C1-RT-6`), and strip routing/facade keys
/// (`project_root`, `verbose`) when the target tool's JSON schema sets
/// `"additionalProperties": false` without declaring them.
pub fn filter_routing_args(args: &Value, tool_def: Option<&Value>) -> Value {
    let Some(obj) = args.as_object() else {
        return args.clone();
    };
    let schema = tool_def.and_then(|d| d.get("inputSchema"));
    let strict = schema
        .and_then(|s| s.get("additionalProperties"))
        .and_then(Value::as_bool)
        == Some(false);
    let props = schema.and_then(|s| s.get("properties"));
    let declared = |k: &str| props.is_some_and(|p| p.get(k).is_some());
    let operator_allow_home = project::allow_home_root_env();

    let mut filtered: Vec<(String, Value)> = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        if matches!(k.as_str(), "allow_home_root" | "allowHomeRoot") && !operator_allow_home {
            continue;
        }
        if strict
            && matches!(
                k.as_str(),
                "project_root" | "projectRoot" | "allow_home_root" | "allowHomeRoot" | "verbose"
            )
            && !declared(k)
        {
            continue;
        }
        filtered.push((k.clone(), v.clone()));
    }
    Value::Object(filtered)
}

/// True when `a` and `b` denote the same directory (after canonicalization / case folding).
pub fn same_root(a: &Path, b: &Path) -> bool {
    mh_hooks::verdict::same_path(a, b)
}

struct PoolEntry {
    backend: Arc<dyn Backend>,
    last_used: Instant,
    in_use: usize,
}

type PoolMap = HashMap<(PathBuf, String), PoolEntry>;

/// Active-call lease on a [`DynamicPool`] backend. While held, `reap_idle`
/// cannot remove or shut down this backend instance; dropping decrements
/// `in_use` and refreshes `last_used`.
pub struct PoolLease {
    entries: Arc<Mutex<PoolMap>>,
    key: (PathBuf, String),
    backend: Arc<dyn Backend>,
}

impl PoolLease {
    pub fn backend(&self) -> &Arc<dyn Backend> {
        &self.backend
    }
}

impl Drop for PoolLease {
    fn drop(&mut self) {
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&self.key) {
            entry.in_use = entry.in_use.saturating_sub(1);
            entry.last_used = Instant::now();
        }
    }
}

/// Callback signature for custom [`DynamicPool`] backend creation.
pub type PoolFactoryFn =
    dyn Fn(&Config, &Path, &str, EventSink) -> Result<Arc<dyn Backend>, String> + Send + Sync;

/// Optional custom backend builder for [`DynamicPool`] (used in tests to verify
/// multi-repo routing without spawning real subprocesses).
#[derive(Clone)]
pub struct PoolFactory(pub Arc<PoolFactoryFn>);

impl std::fmt::Debug for PoolFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PoolFactory(..)")
    }
}

/// Lazy per-`(canonical_root, backend_name)` pool for multi-repo / worktree routing.
#[derive(Default)]
pub struct DynamicPool {
    entries: Arc<Mutex<PoolMap>>,
    factory: Option<PoolFactory>,
}

impl DynamicPool {
    pub fn with_factory(factory: Option<PoolFactory>) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            factory,
        }
    }

    /// Return a leased backend for `(root, backend_name)` or lazily build one
    /// scoped to `root` with `cfg.launch(spec, root)`. Atomically increments
    /// `in_use` under the pool lock so [`Self::reap_idle`] can never shut down
    /// the backend while the lease is held.
    pub fn checkout(
        &self,
        cfg: &Config,
        root: &Path,
        backend_name: &str,
        sink: EventSink,
    ) -> Result<PoolLease, String> {
        let canon = project::canonical(root).unwrap_or_else(|_| root.to_path_buf());
        let key = (canon.clone(), backend_name.to_string());
        {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = map.get_mut(&key) {
                entry.in_use += 1;
                entry.last_used = Instant::now();
                return Ok(PoolLease {
                    entries: self.entries.clone(),
                    key,
                    backend: entry.backend.clone(),
                });
            }
        }
        let backend = match &self.factory {
            Some(f) => (f.0)(cfg, &canon, backend_name, sink)?,
            None => {
                let spec = cfg
                    .backend(backend_name)
                    .ok_or_else(|| format!("unknown backend {backend_name:?}"))?;
                let (launched, env) = cfg.launch(spec, &canon);
                mh_backend::build(&launched, env, &canon, sink)?
            }
        };
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(key.clone()).or_insert_with(|| PoolEntry {
            backend: backend.clone(),
            last_used: Instant::now(),
            in_use: 0,
        });
        entry.in_use += 1;
        entry.last_used = Instant::now();
        Ok(PoolLease {
            entries: self.entries.clone(),
            key,
            backend: entry.backend.clone(),
        })
    }

    /// Remove pooled backends that have been idle longer than `idle_for`, have
    /// zero active leases (`in_use == 0`), and are not in `active_backends`,
    /// returning them so callers can shut them down outside the pool lock.
    pub fn reap_idle(
        &self,
        idle_for: Duration,
        active_backends: &HashSet<String>,
    ) -> Vec<Arc<dyn Backend>> {
        let now = Instant::now();
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let stale_keys: Vec<(PathBuf, String)> = map
            .iter()
            .filter(|((_, name), entry)| {
                entry.in_use == 0
                    && !active_backends.contains(name)
                    && now.saturating_duration_since(entry.last_used) >= idle_for
            })
            .map(|(k, _)| k.clone())
            .collect();
        stale_keys
            .into_iter()
            .filter_map(|k| map.remove(&k).map(|e| e.backend))
            .collect()
    }

    /// Shut down and clear every pooled backend.
    pub fn shutdown_all(&self) {
        let drained: Vec<Arc<dyn Backend>> = {
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().map(|(_, e)| e.backend).collect()
        };
        for b in drained {
            b.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_home_root_external_non_git_and_llm_allow_home_root_override() {
        let home_args = Value::obj(vec![("project_root", Value::str(r"C:\Users\alice"))]);
        assert!(resolve_call_route(&home_args, None, false).is_err());

        // C1-RT-6: LLM-supplied allow_home_root: true MUST be refused when operator flag is off.
        let llm_override = Value::obj(vec![
            ("project_root", Value::str(r"C:\Users\alice")),
            ("allow_home_root", Value::Bool(true)),
        ]);
        assert!(resolve_call_route(&llm_override, None, false).is_err());

        // Operator-level default_allow_home=true still permits an existing home dir.
        if let Some(real_home) = project::home().filter(|p| p.is_dir()) {
            let op_home = Value::obj(vec![(
                "project_root",
                Value::str(real_home.to_string_lossy()),
            )]);
            assert!(resolve_call_route(&op_home, Some(&real_home), true).is_ok());
        }

        let fs_root = Value::obj(vec![("project_root", Value::str("/"))]);
        assert!(resolve_call_route(&fs_root, None, false).is_err());

        // Refuses default project if it is $HOME.
        let empty = Value::obj(vec![]);
        assert!(resolve_call_route(&empty, Some(Path::new(r"C:\Users\alice")), false).is_err());

        // Rejects external non-git directory when switching away from initial repo (`C1-RT-6`).
        let base = std::env::temp_dir().join(format!("mh-router-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo_a = base.join("repo-a");
        let ext_non_git = base.join("outside-non-git");
        std::fs::create_dir_all(repo_a.join(".git")).unwrap();
        std::fs::create_dir_all(&ext_non_git).unwrap();
        let ext_args = Value::obj(vec![(
            "project_root",
            Value::str(ext_non_git.to_string_lossy()),
        )]);
        assert!(resolve_call_route(&ext_args, Some(&repo_a), false).is_err());
        let _ = std::fs::remove_dir_all(&base);

        // Rejects explicit empty/whitespace or non-string project_root.
        let blank = Value::obj(vec![("project_root", Value::str("   "))]);
        assert!(resolve_call_route(&blank, Some(Path::new(r"D:\repo")), false).is_err());
    }

    #[test]
    fn switches_dynamically_between_two_git_repos_and_filters_strict_schemas() {
        let base = std::env::temp_dir().join(format!("mh-router-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo_a = base.join("repo-a");
        let repo_b = base.join("repo-b");
        std::fs::create_dir_all(repo_a.join(".git")).unwrap();
        std::fs::create_dir_all(repo_b.join(".git")).unwrap();
        std::fs::create_dir_all(repo_b.join("crates/core")).unwrap();

        let call_b = Value::obj(vec![(
            "project_root",
            Value::str(repo_b.join("crates/core").to_string_lossy()),
        )]);
        let route = resolve_call_route(&call_b, Some(&repo_a), false).unwrap();
        assert!(route.explicit_root);
        assert!(same_root(route.project_root.as_deref().unwrap(), &repo_b));

        // Strict schema without project_root strips routing keys.
        let strict_def = mh_json::parse(
            r#"{"name":"x","inputSchema":{"type":"object","properties":{"q":{"type":"string"}},"additionalProperties":false}}"#,
        )
        .unwrap();
        let args =
            mh_json::parse(r#"{"q":"hi","project_root":"/repo","allow_home_root":false}"#).unwrap();
        let filtered = filter_routing_args(&args, Some(&strict_def));
        assert_eq!(filtered.get("q").and_then(Value::as_str), Some("hi"));
        assert!(filtered.get("project_root").is_none());

        // Non-strict schema preserves project_root.
        let open_def = mh_json::parse(
            r#"{"name":"x","inputSchema":{"type":"object","properties":{"q":{"type":"string"}}}}"#,
        )
        .unwrap();
        let kept = filter_routing_args(&args, Some(&open_def));
        assert_eq!(
            kept.get("project_root").and_then(Value::as_str),
            Some("/repo")
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dynamic_pool_lease_prevents_idle_reap_while_checked_out() {
        let base = std::env::temp_dir().join(format!("mh-router-lease-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut cfg = Config::builtin();
        cfg.backends.retain(|b| b.name == "stele");

        let pool = DynamicPool::default();
        let sink: EventSink = Arc::new(|_, _| {});
        let lease = pool.checkout(&cfg, &base, "stele", sink).unwrap();
        let active = HashSet::new();
        // Zero idle_for would immediately reap any unleased entry, but active lease protects it.
        assert!(
            pool.reap_idle(Duration::ZERO, &active).is_empty(),
            "MH-P2-4: reap_idle must never evict a leased DynamicPool backend"
        );
        drop(lease);
        let reaped = pool.reap_idle(Duration::ZERO, &active);
        assert_eq!(reaped.len(), 1, "unleased idle backend must be reaped");
        for b in reaped {
            b.shutdown();
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
