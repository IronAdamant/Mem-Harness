//! The merged tool catalog: native tools first, then every backend's tools
//! under their exposed names.

use mh_core::Config;
use mh_json::Value;
use std::collections::HashMap;

/// Where an exposed tool name leads.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// The built-in `harness_status`.
    Status,
    /// The built-in `harness_ask`.
    Ask,
    /// The built-in `harness_template`.
    Template,
    /// The built-in `harness_lint_brief`.
    LintBrief,
    /// `natives[i]`.
    Native(usize),
    /// Backend `i`, with the tool's own (unprefixed) name.
    Backend(usize, String),
}

/// The read-only subset of the catalog (see [`Catalog::read_only`]).
pub struct ReadOnly {
    /// `harness` first, then each backend, with its read-only exposed names.
    pub by_backend: Vec<(String, Vec<String>)>,
    /// Backends whose tools carry no annotations, with why.
    pub unknown: Vec<(String, String)>,
    /// The MCP server name for `mcp__<server>__<tool>`.
    pub server: String,
}

impl ReadOnly {
    /// The line to paste into an agent definition: the host's own
    /// read-only tools, then every read-only harness tool by full name
    /// (single names work in an allow-list; the server wildcard is refused).
    pub fn allow_line(&self) -> String {
        let mut parts: Vec<String> = vec!["Read".into(), "Glob".into(), "Grep".into()];
        for (_, names) in &self.by_backend {
            for n in names {
                parts.push(format!("mcp__{}__{n}", self.server));
            }
        }
        format!("tools: {}", parts.join(", "))
    }

    pub fn to_value(&self) -> Value {
        let mut by = Value::obj(vec![]);
        for (b, names) in &self.by_backend {
            let unknown = self.unknown.iter().find(|(u, _)| u == b);
            by.set(
                b,
                match unknown {
                    Some((_, why)) => Value::str(why.clone()),
                    None => Value::Array(names.iter().cloned().map(Value::str).collect()),
                },
            );
        }
        by
    }
}

#[derive(Default)]
pub struct Catalog {
    /// The tool objects as `tools/list` returns them.
    pub tools: Vec<Value>,
    pub targets: HashMap<String, Target>,
    /// Exposed tool count per backend.
    pub counts: Vec<usize>,
    /// Per backend, how many of its tools `hide_tools`/`only_tools` hid.
    pub hidden: Vec<usize>,
    /// Per backend, the tools it lists (and the proxy exposes) although
    /// their exact name is in its computed disable list: the backend
    /// ignored its `disable_env`. Groups cannot be checked this way.
    pub ignored_disable: Vec<Vec<String>>,
    /// `tools` as JSON, to tell whether a rebuild changed anything.
    pub json: String,
}

impl Catalog {
    /// Build from the native definitions, each with where it leads, and
    /// each backend's name and raw tools. Returns the catalog and one
    /// message per name collision.
    pub fn build(
        cfg: &Config,
        native_defs: &[(Value, Target)],
        backends: &[(&str, &[Value])],
    ) -> (Catalog, Vec<String>) {
        let mut cat = Catalog {
            counts: vec![0; backends.len()],
            hidden: vec![0; backends.len()],
            ignored_disable: vec![Vec::new(); backends.len()],
            ..Catalog::default()
        };
        let mut notes = Vec::new();
        let mut owner_of: HashMap<String, String> = HashMap::new();
        for (i, (def, target)) in native_defs.iter().enumerate() {
            let Some(name) = def.get("name").and_then(Value::as_str) else {
                notes.push(format!("native tool #{i} has no name; skipped"));
                continue;
            };
            if let Some(first) = owner_of.get(name) {
                notes.push(format!(
                    "tool {name:?}: native tool #{i} collides with {first}; kept the first"
                ));
                continue;
            }
            owner_of.insert(name.to_string(), "a native tool".to_string());
            cat.targets.insert(name.to_string(), target.clone());
            cat.tools.push(def.clone());
        }
        for (bi, (bname, tools)) in backends.iter().enumerate() {
            let disabled = cfg.disabled_in(bname);
            for tool in tools.iter() {
                let Some(orig) = tool.get("name").and_then(Value::as_str) else {
                    notes.push(format!(
                        "backend {bname:?} listed a tool without a name; skipped"
                    ));
                    continue;
                };
                if !cfg.tool_visible(bname, orig) {
                    cat.hidden[bi] += 1;
                    continue;
                }
                let exposed = cfg.exposed_name(bname, orig);
                if let Some(first) = owner_of.get(&exposed) {
                    notes.push(format!(
                        "tool {exposed:?}: {bname}'s {orig:?} collides with {first}; kept the first"
                    ));
                    continue;
                }
                let bare = &exposed[bname.len() + 1..];
                if disabled.iter().any(|d| d == orig || d == bare)
                    && !cat.ignored_disable[bi].iter().any(|t| t == orig)
                {
                    cat.ignored_disable[bi].push(orig.to_string());
                }
                let mut def = tool.clone();
                def.set("name", Value::str(exposed.clone()));
                owner_of.insert(exposed.clone(), format!("{bname}'s {orig:?}"));
                cat.targets
                    .insert(exposed, Target::Backend(bi, orig.to_string()));
                cat.tools.push(def);
                cat.counts[bi] += 1;
            }
        }
        cat.json = Value::Array(cat.tools.clone()).to_json();
        (cat, notes)
    }

    /// The tools marked `readOnlyHint: true` (contract C4), by backend
    /// (`harness` for the native ones), and for each backend that lists
    /// tools but marks none, why its list is unknown.
    pub fn read_only(&self, cfg: &Config, backends: &[&str]) -> ReadOnly {
        let mut by: Vec<(String, Vec<String>)> = std::iter::once("harness")
            .chain(backends.iter().copied())
            .map(|b| (b.to_string(), Vec::new()))
            .collect();
        let mut annotated = vec![false; backends.len()];
        for def in &self.tools {
            let Some(name) = def.get("name").and_then(Value::as_str) else {
                continue;
            };
            let slot = match self.targets.get(name) {
                Some(Target::Backend(i, _)) => i + 1,
                Some(_) => 0,
                None => continue,
            };
            let hint = def.get("annotations").and_then(|a| a.get("readOnlyHint"));
            if slot > 0 && hint.is_some() {
                annotated[slot - 1] = true;
            }
            if hint.and_then(Value::as_bool) == Some(true) {
                by[slot].1.push(name.to_string());
            }
        }
        let unknown = backends
            .iter()
            .enumerate()
            .filter(|(i, _)| self.counts.get(*i).copied().unwrap_or(0) > 0 && !annotated[*i])
            .map(|(_, b)| {
                let since = cfg
                    .backend(b)
                    .and_then(|s| s.ready.as_ref())
                    .map(|r| r.since.as_str())
                    .filter(|s| !s.is_empty());
                let why = match since {
                    Some(v) => format!(
                        "unknown: upgrade {b} to {v} or later (its tools carry no readOnlyHint)"
                    ),
                    None => "unknown: its tools carry no readOnlyHint".to_string(),
                };
                (b.to_string(), why)
            })
            .collect();
        ReadOnly {
            by_backend: by,
            unknown,
            server: cfg.server_name.clone(),
        }
    }

    /// Exposed names that look like `name` under another prefix: the same
    /// suffix after stripping a known backend (or `harness`) prefix, else
    /// after the first `_`.
    pub fn similar(&self, name: &str, prefixes: &[&str]) -> Vec<String> {
        let suffix = prefixes
            .iter()
            .filter_map(|p| name.strip_prefix(p).and_then(|r| r.strip_prefix('_')))
            .filter(|s| !s.is_empty())
            .min_by_key(|s| s.len())
            .or_else(|| {
                name.split_once('_')
                    .map(|(_, rest)| rest)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(name);
        let mut out: Vec<String> = self
            .targets
            .keys()
            .filter(|k| {
                k.as_str() != name && (k.as_str() == suffix || k.ends_with(&format!("_{suffix}")))
            })
            .cloned()
            .collect();
        out.sort();
        out.truncate(3);
        out
    }
}
