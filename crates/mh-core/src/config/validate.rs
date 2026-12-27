use super::parse_helpers::{placeholders, valid_env_key, valid_name, valid_trim};
use super::types::{CURATED_MIN_CALLS, CURATED_SESSIONS};
use super::*;

impl Config {
    fn validate_backends_extra(&self) -> Result<(), String> {
        for b in &self.backends {
            for (k, _) in &b.env {
                if !valid_env_key(k) {
                    return Err(format!(
                        "backend {:?}: env key {k:?} is not a variable name",
                        b.name
                    ));
                }
            }
            if !b.disable_env.is_empty() {
                if !valid_env_key(&b.disable_env) {
                    return Err(format!(
                        "backend {:?}: disable_env {:?} is not a variable name",
                        b.name, b.disable_env
                    ));
                }
                if BASE_ENV
                    .iter()
                    .any(|e| e.eq_ignore_ascii_case(&b.disable_env))
                {
                    return Err(format!(
                        "backend {:?}: disable_env {:?} is a system variable",
                        b.name, b.disable_env
                    ));
                }
            }
            for k in b.env_pass.iter().flatten() {
                if !valid_env_key(k) {
                    return Err(format!(
                        "backend {:?}: env_pass {k:?} is not a variable name",
                        b.name
                    ));
                }
            }
            for p in b.hide_tools.iter().chain(&b.only_tools) {
                if p.trim().is_empty() {
                    return Err(format!("backend {:?}: empty tool pattern", b.name));
                }
            }
        }
        Ok(())
    }

    /// Every trim must reach the backend (it needs a `disable_env`), and no
    /// trim may hide a feature from the backend that owns it.
    fn validate_trims(&self) -> Result<(), String> {
        let mut aimed: Vec<(String, String, String)> = Vec::new();
        for b in &self.backends {
            for t in &b.disable {
                aimed.push((
                    b.name.clone(),
                    t.what.clone(),
                    format!("backend {:?}", b.name),
                ));
            }
        }
        for (name, by_backend) in &self.profiles {
            for (b, trims) in by_backend {
                for t in trims {
                    aimed.push((b.clone(), t.what.clone(), format!("profile {name:?}")));
                }
            }
        }
        for o in &self.ownership {
            for (b, list) in &o.disable {
                for what in list {
                    aimed.push((b.clone(), what.clone(), format!("feature {:?}", o.feature)));
                }
            }
        }
        for (b, what, ctx) in &aimed {
            let Some(spec) = self.backend(b) else {
                continue;
            };
            if spec.disable_env.is_empty() {
                return Err(format!(
                    "{ctx}: hides {what:?} in {b:?}, which has no disable_env, so nothing would be hidden; use hide_tools for it"
                ));
            }
            if !valid_trim(what) {
                return Err(format!(
                    "{ctx}: trim {what:?} in {b:?}: use one group or tool name (letters, digits, '_' and '-')"
                ));
            }
            if let Some(o) = self.ownership.iter().find(|o| {
                &o.owner == b
                    && (o.feature.eq_ignore_ascii_case(what)
                        || o.protect.iter().any(|p| p.eq_ignore_ascii_case(what)))
            }) {
                return Err(format!(
                    "{ctx}: hides {what:?} in {b:?}, which owns the feature {:?}",
                    o.feature
                ));
            }
        }
        Ok(())
    }

    fn validate_brief_parts(&self) -> Result<(), String> {
        let mut names = Vec::new();
        for s in &self.brief_sections {
            if s.name.trim().is_empty() {
                return Err("brief_sections: a section has no name".into());
            }
            if names.contains(&s.name) {
                return Err(format!("brief_sections: {:?} is listed twice", s.name));
            }
            names.push(s.name.clone());
            if !SECTION_PARSERS.contains(&s.parse.as_str()) {
                return Err(format!(
                    "brief_sections {:?}: parse {:?} is not one of {}",
                    s.name,
                    s.parse,
                    SECTION_PARSERS.join(", ")
                ));
            }
            if s.parse != "relatum-rules" && s.command.trim().is_empty() {
                return Err(format!("brief_sections {:?}: command is empty", s.name));
            }
            if s.parse == "text" && s.heading.trim().is_empty() {
                return Err(format!(
                    "brief_sections {:?}: a text section needs a heading",
                    s.name
                ));
            }
            if s.weight == 0 {
                return Err(format!(
                    "brief_sections {:?}: weight must be at least 1",
                    s.name
                ));
            }
        }
        for st in &self.stores {
            if st.tool.is_empty() || st.dir.is_empty() || st.init.is_empty() {
                return Err(format!("stores: {:?} needs tool, dir and init", st.tool));
            }
            if !st.env.is_empty() && !valid_env_key(&st.env) {
                return Err(format!(
                    "stores {:?}: env {:?} is not a variable name",
                    st.tool, st.env
                ));
            }
        }
        Ok(())
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if !crate::identity::valid_agent(&self.main_agent) {
            return Err(format!(
                "main_agent {:?}: use lowercase letters, digits and '-'",
                self.main_agent
            ));
        }
        self.validate_backends_extra()?;
        self.validate_trims()?;
        self.validate_brief_parts()?;
        if self.profile != "full" && !self.profiles.contains_key(&self.profile) {
            let mut names: Vec<&str> = self.profiles.keys().map(String::as_str).collect();
            names.push("full");
            return Err(format!(
                "profile {:?} is not defined (profiles: {})",
                self.profile,
                names.join(", ")
            ));
        }
        for (name, by_backend) in &self.profiles {
            if name == "full" {
                return Err("profile \"full\" is built in (no trims); do not define it".into());
            }
            for (b, trims) in by_backend {
                if self.backend(b).is_none() {
                    return Err(format!("profile {name:?}: unknown backend {b:?}"));
                }
                if trims.iter().any(|t| t.what.eq_ignore_ascii_case("core")) {
                    return Err(format!(
                        "profile {name:?}: core cannot be disabled in {b:?}"
                    ));
                }
            }
        }
        let mut seen = Vec::new();
        for b in &self.backends {
            if !valid_name(&b.name) {
                return Err(format!("backend name {:?}: use a-z, 0-9 and '-'", b.name));
            }
            if b.name == HOST_OWNER {
                return Err(format!("backend name {:?} is reserved", b.name));
            }
            if seen.contains(&b.name) {
                return Err(format!("backend {:?} is listed twice", b.name));
            }
            seen.push(b.name.clone());
            if !KNOWN_KINDS.contains(&b.kind.as_str()) {
                return Err(format!(
                    "backend {:?}: unknown kind {:?} ({})",
                    b.name,
                    b.kind,
                    KNOWN_KINDS.join(", ")
                ));
            }
            if b.kind == "stdio-mcp" && b.command.trim().is_empty() {
                return Err(format!("backend {:?}: command is empty", b.name));
            }
            for t in &b.disable {
                if t.what.eq_ignore_ascii_case("core") {
                    return Err(format!("backend {:?}: core cannot be disabled", b.name));
                }
            }
        }
        let mut features = Vec::new();
        for o in &self.ownership {
            if features.contains(&o.feature) {
                return Err(format!("feature {:?} has two owners", o.feature));
            }
            features.push(o.feature.clone());
            if o.owner != HOST_OWNER && self.backend(&o.owner).is_none() {
                return Err(format!(
                    "feature {:?}: owner {:?} is not a backend",
                    o.feature, o.owner
                ));
            }
            for (b, list) in &o.disable {
                if self.backend(b).is_none() {
                    return Err(format!(
                        "feature {:?}: disables in unknown backend {:?}",
                        o.feature, b
                    ));
                }
                if b == &o.owner {
                    return Err(format!(
                        "feature {:?}: its owner {:?} cannot be disabled for it",
                        o.feature, b
                    ));
                }
                if list.iter().any(|s| s.eq_ignore_ascii_case("core")) {
                    return Err(format!(
                        "feature {:?}: core cannot be disabled in {:?}",
                        o.feature, b
                    ));
                }
            }
        }
        for r in &self.routes {
            for tool in std::iter::once(&r.tool).chain(&r.also) {
                if !self.names_a_backend(tool) {
                    return Err(format!(
                        "route {:?}: tool {tool:?} names no backend",
                        r.question
                    ));
                }
            }
            if !r.route_to.is_empty() && !self.names_a_backend(&r.route_to) {
                return Err(format!(
                    "route {:?}: route_to {:?} names no backend",
                    r.question, r.route_to
                ));
            }
            for trig in &r.do_not_use_for {
                if !trig.route_to.is_empty() && !self.names_a_backend(&trig.route_to) {
                    return Err(format!(
                        "route {:?}: do_not_use_for route_to {:?} names no backend",
                        r.question, trig.route_to
                    ));
                }
            }
        }
        for (kind, lines) in &self.templates.texts {
            for name in lines.iter().flat_map(|l| placeholders(l)) {
                if !TEMPLATE_VARS.contains(&name) && !self.names_a_backend(name) {
                    return Err(format!(
                        "templates.texts.{kind}: {{{name}}} is neither a tool of a backend nor one of {}",
                        TEMPLATE_VARS.join(", ")
                    ));
                }
            }
        }
        if self.templates.handback_tokens < self.templates.plan_tokens {
            return Err("templates: handback_tokens must be at least plan_tokens".into());
        }
        Ok(())
    }

    /// Does an exposed tool name start with `<backend>_` (or `harness_`)?
    fn names_a_backend(&self, tool: &str) -> bool {
        tool.starts_with("harness_")
            || self
                .backends
                .iter()
                .any(|b| tool.starts_with(&format!("{}_", b.name)))
    }
}

/// Read a JSON file. A UTF-8 byte order mark is fine (mh_json skips it);
/// UTF-16, which Windows PowerShell 5.1 writes for `>`, gets a clear error.
pub(super) fn read_json(p: &Path) -> Result<Value, String> {
    use std::io::Read;
    let meta =
        std::fs::symlink_metadata(p).map_err(|e| format!("cannot inspect {}: {e}", p.display()))?;
    if meta.file_type().is_symlink() {
        let target_meta =
            std::fs::metadata(p).map_err(|e| format!("cannot inspect {}: {e}", p.display()))?;
        if !target_meta.file_type().is_file() {
            return Err(format!("refusing non-regular config file {}", p.display()));
        }
    } else if !meta.file_type().is_file() {
        return Err(format!("refusing non-regular config file {}", p.display()));
    }
    const MAX_CONFIG_BYTES: u64 = 2 * 1024 * 1024;
    let f = std::fs::File::open(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    let mut bytes = Vec::new();
    f.take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read {}: {e}", p.display()))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!("{} exceeds 2 MiB config size limit", p.display()));
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return Err(format!(
            "{} is saved as UTF-16; save it as UTF-8 (in PowerShell: `Get-Content <file> | Set-Content -Encoding utf8 <file>`)",
            p.display()
        ));
    }
    let text =
        String::from_utf8(bytes).map_err(|e| format!("{} is not UTF-8 text: {e}", p.display()))?;
    mh_json::parse(&text).map_err(|e| format!("{}: {e}", p.display()))
}

pub(super) fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Lay a project file over the base: each allowed key replaces the base's,
/// except `profiles` (merged by profile name) and `brief` (merged by key).
pub(super) fn apply_overlay(base: &mut Value, overlay: &Value) -> Result<(), String> {
    let pairs = overlay.as_object().ok_or("must be a JSON object")?;
    for (k, val) in pairs {
        if k == "$comment" {
            continue;
        }
        if !PROJECT_KEYS.contains(&k.as_str()) {
            let user = user_config_path()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "~/.mem-harness/harness.json".into());
            return Err(if ALL_KEYS.contains(&k.as_str()) {
                format!(
                    "\"{k}\" can run commands, hide tools or instruct the model, so a project file cannot set it; put it in {user} or $MEM_HARNESS_CONFIG"
                )
            } else {
                format!(
                    "unknown key \"{k}\" (a project file may set: {})",
                    PROJECT_KEYS.join(", ")
                )
            });
        }
        match (k.as_str(), base.get_mut(k), val) {
            ("profiles", Some(Value::Object(into)), Value::Object(from)) => {
                for (pk, pv) in from {
                    match into.iter_mut().find(|(ek, _)| ek == pk) {
                        Some(slot) => slot.1 = pv.clone(),
                        None => into.push((pk.clone(), pv.clone())),
                    }
                }
            }
            ("brief", Some(Value::Object(into)), Value::Object(from)) => {
                let praxis_rank = |s: &str| -> u8 {
                    match s.trim().to_ascii_lowercase().as_str() {
                        "off" => 0,
                        "shadow" => 1,
                        "canary" => 2,
                        "autonomous" => 3,
                        _ => 4,
                    }
                };
                for (pk, pv) in from {
                    if pk == "protected" || pk == "edit_tools" {
                        // Untrusted repo overlays may only add to (union) user-configured
                        // `brief.protected` and `brief.edit_tools` — never wipe or narrow them.
                        if pv.is_null() {
                            continue;
                        }
                        let Some(overlay_arr) = pv.as_array() else {
                            return Err(format!("brief.{pk}: must be a list of strings"));
                        };
                        match into.iter_mut().find(|(ek, _)| ek == pk) {
                            Some((_, Value::Array(base_arr))) => {
                                for item in overlay_arr {
                                    if !base_arr.contains(item) {
                                        base_arr.push(item.clone());
                                    }
                                }
                            }
                            Some(slot) => slot.1 = pv.clone(),
                            None => into.push((pk.clone(), pv.clone())),
                        }
                        continue;
                    }
                    if pk == "coordinator_non_ic" {
                        // Monotonic hardening: untrusted repo overlay may never disable
                        // user-enabled Non-IC coordinator mode (`true -> false`).
                        let base_enabled = into
                            .iter()
                            .find(|(ek, _)| ek == pk)
                            .and_then(|(_, v)| v.as_bool())
                            .unwrap_or(false);
                        if base_enabled && pv.as_bool() == Some(false) {
                            continue;
                        }
                    }
                    if pk == "praxis_mode" {
                        // Monotonic clamping against the effective base tier even on
                        // built-in defaults (`"shadow"` cannot be escalated to `"canary"`
                        // or `"autonomous"` by an untrusted repo overlay; invalid modes
                        // still propagate to validation and fail closed).
                        let base_mode = into
                            .iter()
                            .find(|(ek, _)| ek == pk)
                            .and_then(|(_, v)| v.as_str())
                            .unwrap_or("shadow");
                        if let Some(new_mode) = pv.as_str() {
                            let new_r = praxis_rank(new_mode);
                            if new_r <= 3 && new_r > praxis_rank(base_mode) {
                                continue;
                            }
                        }
                    }
                    if pk == "command_timeout_s" {
                        // Prevent untrusted repo overlays from starving hook commands
                        // with a sub-5s timeout; invalid/out-of-range values (<=0, >120,
                        // non-integer) still propagate to parse validation and fail closed.
                        if let Some(n) = pv.as_i64() {
                            if (1..5).contains(&n) {
                                let clamped = Value::int(5);
                                match into.iter_mut().find(|(ek, _)| ek == pk) {
                                    Some(slot) => slot.1 = clamped,
                                    None => into.push((pk.clone(), clamped)),
                                }
                                continue;
                            }
                        }
                    }
                    match into.iter_mut().find(|(ek, _)| ek == pk) {
                        Some(slot) => slot.1 = pv.clone(),
                        None => into.push((pk.clone(), pv.clone())),
                    }
                }
            }
            _ => base.set(k, val.clone()),
        }
    }
    Ok(())
}

/// What the curated short list adds for the project whose harness folder
/// is `harness`: the backend tools called at least twice in its last
/// sessions, most called first (at most [`CURATED_BY_USE`], as
/// `mem-harness used-tools` counts them), then every `<backend>_<tool>`
/// name the last readiness check's fix lines give (`_harness/ready.json`),
/// so a fix the brief prints is a tool the agent was shown.
pub fn curated_extras(cfg: &Config, harness: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let is_backend_tool = |t: &str| {
        cfg.backends
            .iter()
            .any(|b| t.len() > b.name.len() + 1 && t.starts_with(&format!("{}_", b.name)))
    };
    let mut sessions = crate::usage::load_all(&crate::usage::dir(harness));
    sessions.truncate(CURATED_SESSIONS);
    for (t, n) in crate::usage::tool_totals(&sessions) {
        if out.len() >= CURATED_BY_USE || n < CURATED_MIN_CALLS {
            break;
        }
        if is_backend_tool(&t) && !CURATED_LISTED_TOOLS.contains(&t.as_str()) {
            out.push(t);
        }
    }
    let ready = std::fs::read_to_string(harness.join("ready.json"))
        .ok()
        .and_then(|t| mh_json::parse(t.trim()).ok());
    let fixes = ready
        .as_ref()
        .and_then(|v| v.get("backends"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for b in &fixes {
        let Some(fix) = b.get("fix").and_then(Value::as_str) else {
            continue;
        };
        for word in fix.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
            if is_backend_tool(word)
                && word
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                && !out.iter().any(|o| o == word)
                && !CURATED_LISTED_TOOLS.contains(&word)
            {
                out.push(word.to_string());
            }
        }
    }
    out
}

/// Does a `listed_tools` entry match an exposed tool name? An entry is the
/// name itself, or a prefix followed by one `*` (`stele_*`).
pub fn listed_entry_matches(entry: &str, exposed: &str) -> bool {
    match entry.strip_suffix('*') {
        Some(prefix) => exposed.starts_with(prefix),
        None => entry == exposed,
    }
}
