//! `harness.json`: backends, the ownership table and question routes.

mod brief_types;
mod methods;
mod parse;
mod parse_helpers;
mod paths;
mod types;
mod validate;

#[cfg(test)]
mod tests_core;
#[cfg(test)]
mod tests_review;
#[cfg(test)]
mod tests_round3;

pub use brief_types::{
    group_digits, BriefConfig, DEFAULT_DECISION_WORDS, DEFAULT_NUDGE_PATHS, DEFAULT_SAVE_PATHS,
    TEMPLATE_VARS,
};
pub use parse_helpers::{placeholders, DEFAULT_EDIT_TOOLS, DEFAULT_SAVE_TOOLS};
pub use paths::{
    normalize_match_path, normalize_match_path_for, normalize_ntfs_segment, path_matches,
    path_matches_for, path_matches_with_case, valid_path_pattern,
};
pub use types::{
    BackendSpec, NegativeTrigger, Ownership, ReadySpec, Route, SectionSpec, StorageSpec, StoreSpec,
    Templates, Trim, BASE_ENV, COUNCIL_TEMPLATES, CURATED_BY_USE, CURATED_LISTED_TOOLS, HOST_OWNER,
    KNOWN_KINDS, ROLE_KERNELS, ROLE_WORDS, SEAL_HUB, SEAL_HUB_AGENTS_NAME, SEAL_HUB_TOOLS_ENV,
    SEAL_PUT, SECTION_PARSERS,
};
pub use validate::{curated_extras, listed_entry_matches};

use mh_json::Value;
use parse::parse_config;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use validate::{apply_overlay, read_json, same_file};

/// The configuration shipped in the binary.
pub const DEFAULT_JSON: &str = include_str!("../../default-harness.json");
#[derive(Clone, Debug)]
pub struct Config {
    pub main_agent: String,
    pub brief: BriefConfig,
    pub backends: Vec<BackendSpec>,
    pub ownership: Vec<Ownership>,
    pub routes: Vec<Route>,
    /// The active profile's name (`full` means no profile trims).
    pub profile: String,
    /// Profile name -> backend -> extra trims. Profiles only hide more;
    /// they never re-enable what ownership hides.
    pub profiles: BTreeMap<String, BTreeMap<String, Vec<Trim>>>,
    pub stores: Vec<StoreSpec>,
    pub brief_sections: Vec<SectionSpec>,
    /// Folder names listed in each repository's `.git/info/exclude` (see
    /// [`crate::storage::ensure_git_exclude`]): store folders that must
    /// never be committed, should a tool write one there anyway.
    pub git_exclude: Vec<String>,
    pub templates: Templates,
    /// The name Claude Code knows this server by (`claude mcp add ...
    /// mem-harness`), for the `mcp__<server>__<tool>` names of an
    /// agent definition's allow-list.
    pub server_name: String,
    /// The short list (`listed_tools`): when set, `tools/list` holds only
    /// the tools that are on and match an entry (an exposed name, or a
    /// prefix ending in `*`), plus the native `harness_*` tools; the rest
    /// stay callable through `harness_call`. It only narrows what is
    /// listed, never turns a tool on, so a project file may set it.
    pub listed_tools: Option<Vec<String>>,
    /// `listed_tools` is `"curated"`: the list is the harness's own
    /// ([`CURATED_LISTED_TOOLS`] plus [`curated_extras`]), so an entry whose
    /// tool is off is left out, not reported as a mistake.
    pub listed_curated: bool,
    /// Where the config came from (`built-in`, a file path, plus any
    /// project overlay).
    pub source: String,
    /// Idle timeout (seconds) after which lazily spawned backend children are
    /// reaped (`0` disables idle reaping; default `600`).
    pub idle_reap_s: u64,
    /// Optional explicit host profile configured in user `harness.json`.
    pub host: Option<crate::HostKind>,
}

/// Top-level keys a project's `.mem-harness/harness.json` may set. It is
/// read from whatever repository Claude Code opens, so it can only pick a
/// profile the user defined and change brief settings. Everything that
/// runs commands, hides tools, or writes text the model reads as the
/// harness's guidance (`backends`, `stores`, `brief_sections`, `profiles`,
/// `ownership`, `routes`, `templates`) comes only from the user's own config.
/// `listed_tools` is allowed: it only hides tools from the list (each one
/// stays callable through `harness_call`), carries no text, and cannot
/// list a tool that is off.
pub const PROJECT_KEYS: &[&str] = &["version", "profile", "brief", "main_agent", "listed_tools"];

/// Most entries `listed_tools` may hold.
pub const LISTED_TOOLS_MAX: usize = 200;

const ALL_KEYS: &[&str] = &[
    "version",
    "profile",
    "profiles",
    "brief",
    "main_agent",
    "listed_tools",
    "routes",
    "ownership",
    "backends",
    "stores",
    "brief_sections",
    "git_exclude",
    "templates",
    "server_name",
    "idle_reap_s",
    "host",
    "$comment",
];

/// The user's own config: `~/.mem-harness/harness.json`, with `~` from
/// [`crate::project::home`] (`USERPROFILE` first on Windows).
pub fn user_config_path() -> Option<PathBuf> {
    if let Some(mh_home) = crate::storage::harness_home() {
        return Some(mh_home.join("harness.json"));
    }
    Some(
        crate::project::home()?
            .join(".mem-harness")
            .join("harness.json"),
    )
}

/// Does `pattern` match `name`? `*` matches any run of characters.
pub fn glob(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !name.starts_with(first) || name.len() < first.len() + last.len() || !name.ends_with(last) {
        return false;
    }
    let mut rest = &name[first.len()..name.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(at) => rest = &rest[at + mid.len()..],
            None => return false,
        }
    }
    true
}

impl Config {
    /// The config shipped in the binary (no environment, no files).
    pub fn builtin() -> Config {
        Config::from_json(DEFAULT_JSON, "built-in").expect("built-in config is valid")
    }

    /// The config for a project. The base is `$MEM_HARNESS_CONFIG`, else
    /// `~/.mem-harness/harness.json`, else the built-in one; these are the
    /// user's own and may name commands. `<project>/.mem-harness/harness.json`
    /// is then laid over it, limited to [`PROJECT_KEYS`]. Last,
    /// `$MEM_HARNESS_PROFILE` picks the profile. Every problem is an `Err`.
    pub fn load(project: &Path) -> Result<Config, String> {
        let explicit = match std::env::var("MEM_HARNESS_CONFIG") {
            Ok(p) if !p.trim().is_empty() => {
                let p = PathBuf::from(p.trim());
                // A relative path would be read from the folder Claude Code
                // was opened in, which is the repository: not the user's own.
                if !p.is_absolute() {
                    return Err(format!(
                        "MEM_HARNESS_CONFIG {} must be an absolute path",
                        p.display()
                    ));
                }
                Some(p)
            }
            _ => None,
        };
        let base_path = explicit
            .clone()
            .or_else(|| user_config_path().filter(|p| p.is_file()));
        let (mut v, mut source) = match &base_path {
            Some(p) => (read_json(p)?, p.display().to_string()),
            None => (
                mh_json::parse(DEFAULT_JSON).map_err(|e| format!("built-in: {e}"))?,
                "built-in".to_string(),
            ),
        };
        let user_pinned_praxis = base_path.is_some()
            && v.get("brief")
                .and_then(|b| b.get("praxis_mode"))
                .is_some();
        let overlay = project.join(".mem-harness").join("harness.json");
        let same = base_path.as_ref().is_some_and(|b| same_file(b, &overlay));
        if overlay.is_file() && !same {
            let o = read_json(&overlay)?;
            let shown = overlay.display().to_string();
            apply_overlay(&mut v, &o, user_pinned_praxis).map_err(|e| format!("{shown}: {e}"))?;
            source = format!("{source} + {shown}");
        }
        if let Some(p) = std::env::var("MEM_HARNESS_PROFILE")
            .ok()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
        {
            v.set("profile", Value::str(p));
            source = format!("{source} (MEM_HARNESS_PROFILE)");
        }
        if matches!(v.get("listed_tools"), None | Some(Value::Null)) {
            if let Ok(raw) = std::env::var("MEM_HARNESS_SHORTLIST") {
                let flag = raw.trim().to_ascii_lowercase();
                if matches!(flag.as_str(), "1" | "true" | "yes" | "curated") {
                    v.set("listed_tools", Value::str("curated"));
                    source = format!("{source} (MEM_HARNESS_SHORTLIST)");
                }
            }
        }
        let mut cfg = parse_config(&v, &source).map_err(|e| format!("{source}: {e}"))?;
        cfg.validate().map_err(|e| format!("{source}: {e}"))?;
        if cfg.listed_curated {
            if let Some(h) = crate::inbox::harness_dir(project) {
                let extras = curated_extras(&cfg, &h);
                cfg.add_listed(extras);
            }
        }
        Ok(cfg)
    }

    /// Add names to the short list (each once).
    pub fn add_listed(&mut self, names: Vec<String>) {
        if let Some(list) = &mut self.listed_tools {
            for n in names {
                if !list.contains(&n) && list.len() < LISTED_TOOLS_MAX {
                    list.push(n);
                }
            }
        }
    }

    pub fn from_json(text: &str, source: &str) -> Result<Config, String> {
        let v = mh_json::parse(text).map_err(|e| format!("{source}: {e}"))?;
        let cfg = parse_config(&v, source).map_err(|e| format!("{source}: {e}"))?;
        cfg.validate().map_err(|e| format!("{source}: {e}"))?;
        Ok(cfg)
    }

    /// Resolve the active [`crate::HostProfile`], preferring an explicit CLI
    /// override over `config.host`, else auto-detecting from environment.
    pub fn host_profile(&self, override_host: Option<crate::HostKind>) -> crate::HostProfile {
        let kind = override_host
            .or(self.host)
            .unwrap_or_else(crate::HostKind::detect_from_env);
        crate::HostProfile::for_host(kind, self.brief.shared_worktree_locks)
    }

    pub fn backend(&self, name: &str) -> Option<&BackendSpec> {
        self.backends.iter().find(|b| b.name == name)
    }
}
