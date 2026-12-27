//! The merged tool catalog: native tools first, then every backend's tools
//! under their exposed names.

use mh_core::Config;
use mh_json::Value;
use std::collections::{HashMap, HashSet};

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
    /// The built-in `harness_code_impact` composite facade.
    CodeImpact,
    /// The built-in `harness_verify_diff` composite facade.
    VerifyDiff,
    /// The built-in `harness_remember` composite facade.
    Remember,
    /// The built-in `harness_recall` composite facade.
    Recall,
    /// The built-in `harness_call` (only with a short list).
    Call,
    /// `natives[i]`.
    Native(usize),
    /// Backend `i`, with the tool's own (unprefixed) name.
    Backend(usize, String),
}

/// How many of the read-only tools the short list hides
/// [`ReadOnly::not_listed_line`] names.
const NOT_LISTED_SHOWN: usize = 8;

/// The tools a reviewer needs that are not read-only: Probatio's seeded
/// faults, for a lane reviewer (field report of 2026-12-11: "seeded faults
/// are the most valuable review technique ... and reviewers do them by
/// hand"). Each is (backend, its own tool name, what it writes). They are
/// kept out of [`ReadOnly::allow_line`], which stays read-only, and added
/// by [`ReadOnly::reviewer_line`].
pub const SEEDED_FAULT_TOOLS: &[(&str, &str, &str)] = &[
    (
        "probatio",
        "mutate_diff",
        "with worktree_root and targetDir: its out folder in the worktree (.probatio/diff/) and mutant trees in Probatio's cache; targetDir is only read. Without them the baseline runs in the package and writes its target/",
    ),
    (
        "probatio",
        "mutate_patch",
        "mutant trees in Probatio's cache; with faults also the worktree's .probatio/faults/",
    ),
    (
        "probatio",
        "seed_faults",
        "a scratch copy of the worktree in Probatio's cache, where the faults are applied; the worktree itself is only read",
    ),
    ("probatio", "cancel_job", "nothing: it stops a Probatio job"),
];

/// The read-only subset of the catalog (see [`Catalog::read_only`]).
pub struct ReadOnly {
    /// `harness` first, then each backend, with its read-only exposed names.
    pub by_backend: Vec<(String, Vec<String>)>,
    /// Backends whose tools carry no annotations, with why.
    pub unknown: Vec<(String, String)>,
    /// The MCP server name for `mcp__<server>__<tool>`.
    pub server: String,
    /// Read-only tools that are on but not listed (`listed_tools`): an
    /// agent definition cannot name them, so they are not in
    /// [`ReadOnly::allow_line`].
    pub not_listed: Vec<String>,
    /// The [`SEEDED_FAULT_TOOLS`] that are on and listed: (exposed name,
    /// what it writes).
    pub seeded: Vec<(String, String)>,
}

impl ReadOnly {
    /// Host-aware allow-list line (`Read, Glob, Grep` for Claude; `read_file,
    /// run_command, call_mcp_tool` for AGY) plus every listed read-only harness tool.
    pub fn allow_line_for(&self, profile: &mh_core::HostProfile) -> String {
        let mut names = Vec::new();
        for (_, list) in &self.by_backend {
            names.extend(list.iter().cloned());
        }
        profile.allow_line(&self.server, &names)
    }

    /// Host-aware reviewer allow-list line including Probatio seeded-fault tools.
    pub fn reviewer_line_for(&self, profile: &mh_core::HostProfile) -> String {
        let mut names = Vec::new();
        for (_, list) in &self.by_backend {
            names.extend(list.iter().cloned());
        }
        profile.reviewer_line(&self.server, &names, &self.seeded)
    }

    /// The line to paste into an agent definition (Claude Code defaults):
    /// the host's own read-only tools, then every read-only harness tool by full name.
    pub fn allow_line(&self) -> String {
        self.allow_line_for(&mh_core::HostProfile::for_host(
            mh_core::HostKind::Claude,
            false,
        ))
    }

    /// The line for a reviewer that seeds faults (Claude Code defaults).
    pub fn reviewer_line(&self) -> String {
        self.reviewer_line_for(&mh_core::HostProfile::for_host(
            mh_core::HostKind::Claude,
            false,
        ))
    }

    /// `{<exposed name>: <what it writes>}` of the seeded-fault tools.
    pub fn seeded_value(&self) -> Value {
        let mut v = Value::obj(vec![]);
        for (n, w) in &self.seeded {
            v.set(n, Value::str(w.clone()));
        }
        v
    }

    /// The line that says which read-only tools the short list hides,
    /// with the fix; `None` when it hides none.
    pub fn not_listed_line(&self) -> Option<String> {
        let n = self.not_listed.len();
        (n > 0).then(|| {
            let mut names = self.not_listed[..n.min(NOT_LISTED_SHOWN)].join(", ");
            if n > NOT_LISTED_SHOWN {
                names.push_str(&format!(
                    " and {} more (mem-harness read-only-tools --json lists them)",
                    n - NOT_LISTED_SHOWN
                ));
            }
            let (are, it, them) = if n == 1 {
                (" is", "it", "it")
            } else {
                ("s are", "the ones it needs", "them")
            };
            format!(
                "{n} read-only tool{are} not listed (listed_tools), so not in the allow-list: {names}; add {it} to listed_tools for a reviewer to call {them}"
            )
        })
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
    /// Every tool that is on, natives first: what `harness_ask` and
    /// `harness_call` reach.
    pub tools: Vec<Value>,
    /// What `tools/list` returns: `tools` narrowed by the short list
    /// (`listed_tools`); natives are always listed. Without a short list,
    /// all of `tools`.
    pub listed: Vec<Value>,
    /// The names in `listed`.
    pub listed_names: HashSet<String>,
    /// Exposed names muted from `listed` by host native-overlap suppression
    /// (e.g. `vigil_*`, `hub_*`, `libellus_board` under `--host agy`).
    pub muted_names: HashSet<String>,
    pub targets: HashMap<String, Target>,
    /// Exposed tool count per backend.
    pub counts: Vec<usize>,
    /// Per backend, how many of its tools `hide_tools`/`only_tools` hid.
    pub hidden: Vec<usize>,
    /// Per backend, the tools it lists (and the proxy exposes) although
    /// their exact name is in its computed disable list: the backend
    /// ignored its `disable_env`. Groups cannot be checked this way.
    pub ignored_disable: Vec<Vec<String>>,
    /// `listed` as JSON, to tell whether a rebuild changed what the
    /// client sees.
    pub json: String,
}

impl Catalog {
    /// Build from the native definitions, each with where it leads, and
    /// each backend's name and raw tools, applying `host_profile`
    /// native-overlap suppression (muting overlapping `hub` messaging, `vigil`
    /// watchman, and `libellus` board tools from default AGY `listed` menu
    /// unless `shared_worktree_locks: true`). Returns the catalog and one
    /// message per name collision.
    pub fn build_for_host(
        cfg: &Config,
        host_profile: &mh_core::HostProfile,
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
        // C1-RT-10: hide lead-only tools (`harness_measure`, `legatus_*`) from
        // `tools/list` whenever a sub-agent env (`MEM_HARNESS_SUBAGENT=1` or
        // `LEGATUS_SUBAGENT=1`) is active.
        let hide_lead_only = mh_core::is_subagent_env();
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
            if !(hide_lead_only && mh_core::is_lead_only_tool(name)) {
                cat.listed.push(def.clone());
                cat.listed_names.insert(name.to_string());
            }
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
                // The short list, AGY native-overlap suppression, and sub-agent
                // lead-only filtering narrow what is listed in `tools/list`.
                if (hide_lead_only && mh_core::is_lead_only_tool(&exposed))
                    || host_profile.is_native_overlap_muted(&exposed)
                {
                    cat.muted_names.insert(exposed.clone());
                } else if cfg.short_listed(&exposed) {
                    cat.listed.push(def.clone());
                    cat.listed_names.insert(exposed.clone());
                }
                cat.targets
                    .insert(exposed, Target::Backend(bi, orig.to_string()));
                cat.tools.push(def);
                cat.counts[bi] += 1;
            }
        }
        cat.json = Value::Array(cat.listed.clone()).to_json();
        (cat, notes)
    }

    /// The tools marked `readOnlyHint: true` (contract C4), by backend
    /// (`harness` for the native ones), and for each backend that lists
    /// tools but marks none, why its list is unknown.
    /// The tools marked `readOnlyHint: true` (contract C4), by backend
    /// (`harness` for the native ones), preferring Probatio's live
    /// `reviewer_tools` (from `probatio ready --json`) over the built-in
    /// [`SEEDED_FAULT_TOOLS`] fallback when non-empty.
    pub fn read_only_with_reviewer_tools(
        &self,
        cfg: &Config,
        backends: &[&str],
        probatio_reviewer_tools: &[(String, String)],
    ) -> ReadOnly {
        let mut by: Vec<(String, Vec<String>)> = std::iter::once("harness")
            .chain(backends.iter().copied())
            .map(|b| (b.to_string(), Vec::new()))
            .collect();
        let mut annotated = vec![false; backends.len()];
        let mut not_listed = Vec::new();
        let mut seeded = Vec::new();
        for def in &self.tools {
            let Some(name) = def.get("name").and_then(Value::as_str) else {
                continue;
            };
            let slot = match self.targets.get(name) {
                Some(Target::Backend(i, _)) => i + 1,
                Some(_) => 0,
                None => continue,
            };
            if let Some(Target::Backend(i, own)) = self.targets.get(name) {
                let writes = if backends.get(*i) == Some(&"probatio")
                    && !probatio_reviewer_tools.is_empty()
                {
                    probatio_reviewer_tools
                        .iter()
                        .find(|(t, _)| t == own)
                        .map(|(_, w)| w.as_str())
                } else {
                    SEEDED_FAULT_TOOLS
                        .iter()
                        .find(|(b, t, _)| backends.get(*i) == Some(b) && own == t)
                        .map(|(_, _, w)| *w)
                };
                if let (Some(w), true) = (writes, self.listed_names.contains(name)) {
                    seeded.push((name.to_string(), w.to_string()));
                }
            }
            if let Some(Target::VerifyDiff) = self.targets.get(name) {
                if self.listed_names.contains(name)
                    && (self.targets.contains_key("probatio_mutate_diff")
                        || self.targets.contains_key("bilanx_replay"))
                {
                    seeded.push((
                        name.to_string(),
                        "chains probatio_mutate_diff (writes .probatio/diff/ & mutant cache) and optional bilanx_replay".to_string(),
                    ));
                }
            }
            let hint = def.get("annotations").and_then(|a| a.get("readOnlyHint"));
            if slot > 0 && hint.is_some() {
                annotated[slot - 1] = true;
            }
            if hint.and_then(Value::as_bool) == Some(true) {
                // Lead-only tools (`harness_measure`, `legatus_*`) are never offered to sub-agents.
                if mh_core::is_lead_only_tool(name) {
                    continue;
                }
                if self.listed_names.contains(name) {
                    by[slot].1.push(name.to_string());
                } else if !self.muted_names.contains(name) {
                    not_listed.push(name.to_string());
                }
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
            not_listed,
            seeded,
        }
    }

    /// The short list's entries that match no tool that is on, each as a
    /// line saying why. `down` names the backends that have not listed
    /// their tools (failed, or still starting), with their state: an
    /// entry under one of them may match once it is up.
    pub fn unmatched(&self, cfg: &Config, down: &[(String, String)]) -> Vec<String> {
        let Some(list) = &cfg.listed_tools else {
            return Vec::new();
        };
        // The curated list is the harness's own: an entry whose tool is off
        // is simply not listed (a field report: "hub_plan_get matches no
        // tool that is on in hub", from a list nobody there wrote).
        if cfg.listed_curated {
            return Vec::new();
        }
        let mut out = Vec::new();
        for e in list {
            if self
                .targets
                .keys()
                .any(|t| mh_core::config::listed_entry_matches(e, t))
            {
                continue;
            }
            let bare = e.trim_end_matches('*');
            let owner = cfg
                .backends
                .iter()
                .filter(|b| bare.starts_with(&format!("{}_", b.name)))
                .max_by_key(|b| b.name.len());
            out.push(match owner {
                Some(b) => match down.iter().find(|(n, _)| n == &b.name) {
                    Some((_, why)) => format!(
                        "{e}: {} has not listed its tools ({why}); see harness_status",
                        b.name
                    ),
                    None => format!(
                        "{e}: matches no tool that is on in {}; check the name with harness_ask, or it is switched off",
                        b.name
                    ),
                },
                None if bare.starts_with("harness_") => {
                    format!("{e}: matches no harness tool; harness_* tools are always listed")
                }
                None => format!("{e}: names no backend; tool names are <backend>_<tool>"),
            });
        }
        out
    }

    /// For `harness_status`, `doctor`: how many tools are listed of how
    /// many are on, the short list and its entries that match nothing.
    pub fn listing_value(&self, cfg: &Config, down: &[(String, String)]) -> Value {
        let unmatched = self.unmatched(cfg, down);
        Value::obj(vec![
            ("listed", Value::int(self.listed.len() as i64)),
            ("on", Value::int(self.tools.len() as i64)),
            (
                "listed_tools",
                match &cfg.listed_tools {
                    Some(l) => Value::Array(l.iter().cloned().map(Value::str).collect()),
                    None => Value::Null,
                },
            ),
            (
                "unmatched",
                Value::Array(unmatched.into_iter().map(Value::str).collect()),
            ),
        ])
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
        let hide_lead_only = mh_core::is_subagent_env();
        let mut out: Vec<String> = self
            .targets
            .keys()
            .filter(|k| {
                !(hide_lead_only && mh_core::is_lead_only_tool(k))
                    && k.as_str() != name
                    && (k.as_str() == suffix || k.ends_with(&format!("_{suffix}")))
            })
            .cloned()
            .collect();
        out.sort();
        out.truncate(3);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field report: "hub_plan_get: matches no tool that is on in hub",
    /// from the curated list nobody in the project wrote. A curated entry
    /// whose tool is off is left out silently; a user's own entry is still
    /// reported.
    #[test]
    fn a_curated_entry_that_is_off_is_not_reported() {
        let mut cfg = Config::builtin();
        cfg.listed_tools = Some(vec!["hub_plan_get".into()]);
        let cat = Catalog::default();
        assert_eq!(cat.unmatched(&cfg, &[]).len(), 1);
        cfg.listed_curated = true;
        assert!(cat.unmatched(&cfg, &[]).is_empty());
    }

    /// The line stays short in harness_status: a count, the first few
    /// names, and where the rest are.
    #[test]
    fn the_not_listed_line_names_a_few_and_says_where_the_rest_are() {
        let ro = |n: usize| ReadOnly {
            by_backend: Vec::new(),
            unknown: Vec::new(),
            server: "mem-harness".into(),
            not_listed: (0..n).map(|i| format!("t_{i}")).collect(),
            seeded: Vec::new(),
        };
        assert_eq!(ro(0).not_listed_line(), None);
        assert_eq!(
            ro(1).not_listed_line().unwrap(),
            "1 read-only tool is not listed (listed_tools), so not in the allow-list: t_0; add it to listed_tools for a reviewer to call it"
        );
        let line = ro(NOT_LISTED_SHOWN + 3).not_listed_line().unwrap();
        assert!(
            line.starts_with("11 read-only tools are not listed"),
            "{line}"
        );
        assert!(
            line.contains("t_7 and 3 more (mem-harness read-only-tools --json lists them)"),
            "{line}"
        );
        assert!(!line.contains("t_8"), "{line}");
    }
}
