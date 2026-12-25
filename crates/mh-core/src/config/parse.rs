use super::parse_helpers::*;
use super::*;
use mh_json::Value;
use std::collections::BTreeMap;

pub(super) fn parse_config(v: &Value, _source: &str) -> Result<Config, String> {
    match v.get("version").and_then(Value::as_i64) {
        Some(1) => {}
        _ => return Err("\"version\" must be 1".into()),
    }
    if let Some(pairs) = v.as_object() {
        for (k, _) in pairs {
            if !ALL_KEYS.contains(&k.as_str()) {
                return Err(format!("unknown key \"{k}\""));
            }
        }
    }
    let main_agent = match v.get("main_agent") {
        None => "main".to_string(),
        Some(m) => m
            .as_str()
            .ok_or("\"main_agent\" must be a string")?
            .to_string(),
    };
    let b = v.get("brief").cloned().unwrap_or(Value::obj(vec![]));
    if b.as_object().is_none() {
        return Err("\"brief\" must be an object".into());
    }
    known_keys(
        &b,
        &[
            "budget_chars",
            "command_timeout_s",
            "nudge_on_stop",
            "save_unrecorded_on_compact",
            "save_tools",
            "save_paths",
            "edit_tools",
            "nudge_when",
            "nudge_paths",
            "decision_words",
            "protected",
            "context_check",
            "feed_spend",
            "ask_handback",
            "quiet_minutes",
            "first_edit_hint",
            "save_handbacks",
            "handbacks_keep",
            "handbacks_days",
            "coordinator_non_ic",
            "conditional_activation",
            "praxis_mode",
            "shared_worktree_locks",
        ],
        "brief",
    )?;
    let patterns = |key: &str, default: &[&str]| -> Result<Vec<String>, String> {
        let list = match b.get(key) {
            None => return Ok(default.iter().map(|s| s.to_string()).collect()),
            some => str_list(some, &format!("brief.{key}"))?,
        };
        if list.len() > 64 {
            return Err(format!("brief.{key}: at most 64 entries"));
        }
        for p in &list {
            if !valid_path_pattern(p) {
                return Err(format!(
                    "brief.{key}: {p:?} is not a path pattern (relative, `/`-separated; letters, digits and . _ - / * @ + only)"
                ));
            }
        }
        Ok(list)
    };
    let nudge_when = match b.get("nudge_when") {
        None => "rules".to_string(),
        Some(x) => match x.as_str() {
            Some(s @ ("rules" | "edits")) => s.to_string(),
            _ => return Err("brief.nudge_when: \"rules\" or \"edits\" expected".into()),
        },
    };
    const PRAXIS_MODE_ERR: &str =
        "brief.praxis_mode: \"off\", \"shadow\", \"canary\" or \"autonomous\" expected";
    let praxis_mode = match b.get("praxis_mode") {
        None => "shadow".to_string(),
        Some(x) => match x.as_str() {
            Some(s @ ("off" | "shadow" | "canary" | "autonomous")) => s.to_string(),
            _ => return Err(PRAXIS_MODE_ERR.into()),
        },
    };
    let decision_words = match b.get("decision_words") {
        None => DEFAULT_DECISION_WORDS
            .iter()
            .map(|s| s.to_string())
            .collect(),
        some => str_list(some, "brief.decision_words")?
            .into_iter()
            .map(|w| w.trim().to_lowercase())
            .filter(|w| !w.is_empty())
            .collect(),
    };
    let brief = BriefConfig {
        budget_chars: int_in(&b, "budget_chars", 8000, 500, 100_000, "brief")? as usize,
        command_timeout_s: int_in(&b, "command_timeout_s", 10, 1, 120, "brief")?,
        nudge_on_stop: bool_or(&b, "nudge_on_stop", true, "brief")?,
        save_unrecorded_on_compact: bool_or(&b, "save_unrecorded_on_compact", true, "brief")?,
        save_tools: match b.get("save_tools") {
            None => DEFAULT_SAVE_TOOLS.iter().map(|s| s.to_string()).collect(),
            some => str_list(some, "brief.save_tools")?,
        },
        save_paths: patterns("save_paths", DEFAULT_SAVE_PATHS)?,
        edit_tools: match b.get("edit_tools") {
            None => DEFAULT_EDIT_TOOLS.iter().map(|s| s.to_string()).collect(),
            some => str_list(some, "brief.edit_tools")?,
        },
        nudge_when,
        nudge_paths: patterns("nudge_paths", DEFAULT_NUDGE_PATHS)?,
        decision_words,
        protected: patterns("protected", &[])?,
        context_check: bool_or(&b, "context_check", true, "brief")?,
        feed_spend: bool_or(&b, "feed_spend", true, "brief")?,
        ask_handback: bool_or(&b, "ask_handback", true, "brief")?,
        quiet_minutes: int_in(&b, "quiet_minutes", 30, 0, 1440, "brief")?,
        first_edit_hint: bool_or(&b, "first_edit_hint", true, "brief")?,
        save_handbacks: bool_or(&b, "save_handbacks", true, "brief")?,
        handbacks_keep: int_in(&b, "handbacks_keep", 200, 1, 100_000, "brief")?,
        handbacks_days: int_in(&b, "handbacks_days", 30, 1, 3650, "brief")?,
        coordinator_non_ic: bool_or(&b, "coordinator_non_ic", false, "brief")?,
        conditional_activation: bool_or(&b, "conditional_activation", true, "brief")?,
        praxis_mode,
        shared_worktree_locks: bool_or(&b, "shared_worktree_locks", false, "brief")?,
    };

    let mut backends = Vec::new();
    for (i, b) in v
        .get("backends")
        .and_then(Value::as_array)
        .ok_or("\"backends\" must be a list")?
        .iter()
        .enumerate()
    {
        let ctx = format!("backends[{i}]");
        known_keys(
            b,
            &[
                "name",
                "kind",
                "command",
                "args",
                "env",
                "disable_env",
                "strip_prefix",
                "disable",
                "role",
                "handshake_s",
                "call_s",
                "env_pass",
                "hide_tools",
                "only_tools",
                "keep_children",
                "storage",
                "ready",
                "settings",
            ],
            &ctx,
        )?;
        let env = match b.get("env") {
            None => Vec::new(),
            Some(Value::Object(pairs)) => pairs
                .iter()
                .map(|(k, val)| {
                    val.as_str()
                        .map(|s| (k.clone(), s.to_string()))
                        .ok_or_else(|| format!("{ctx}.env.{k}: string expected"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(format!("{ctx}.env: object expected")),
        };
        let mut disable = Vec::new();
        if let Some(list) = b.get("disable") {
            for d in list
                .as_array()
                .ok_or_else(|| format!("{ctx}.disable: list expected"))?
            {
                disable.push(match d {
                    Value::Str(s) => Trim {
                        what: s.clone(),
                        why: String::new(),
                    },
                    _ => Trim {
                        what: str_field(d, "what", &ctx)?,
                        why: opt_str(d, "why"),
                    },
                });
            }
        }
        let kind = b
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("stdio-mcp")
            .to_string();
        backends.push(BackendSpec {
            name: str_field(b, "name", &ctx)?,
            command: match b.get("command") {
                None if kind != "stdio-mcp" => String::new(),
                _ => str_field(b, "command", &ctx)?,
            },
            kind,
            args: str_list(b.get("args"), &format!("{ctx}.args"))?,
            env,
            disable_env: opt_str(b, "disable_env"),
            strip_prefix: opt_str(b, "strip_prefix"),
            disable,
            role: opt_str(b, "role"),
            handshake_s: int_in(b, "handshake_s", 20, 1, 600, &ctx)?,
            call_s: int_in(b, "call_s", 3600, 1, 86_400, &ctx)?,
            env_pass: match b.get("env_pass") {
                None => None,
                some => Some(str_list(some, &format!("{ctx}.env_pass"))?),
            },
            hide_tools: str_list(b.get("hide_tools"), &format!("{ctx}.hide_tools"))?,
            only_tools: str_list(b.get("only_tools"), &format!("{ctx}.only_tools"))?,
            keep_children: bool_or(b, "keep_children", false, &ctx)?,
            storage: match b.get("storage") {
                None => None,
                Some(st) => Some(storage_spec(st, &format!("{ctx}.storage"))?),
            },
            ready: match b.get("ready") {
                None | Some(Value::Null) => None,
                Some(r) => Some(ready_spec(r, &format!("{ctx}.ready"))?),
            },
            raw: b.clone(),
        });
    }

    let mut ownership = Vec::new();
    if let Some(list) = v.get("ownership") {
        for (i, o) in list
            .as_array()
            .ok_or("\"ownership\" must be a list")?
            .iter()
            .enumerate()
        {
            let ctx = format!("ownership[{i}]");
            known_keys(o, &["feature", "owner", "why", "disable", "protect"], &ctx)?;
            let mut disable = BTreeMap::new();
            if let Some(d) = o.get("disable") {
                for (k, val) in d
                    .as_object()
                    .ok_or_else(|| format!("{ctx}.disable: object expected"))?
                {
                    disable.insert(
                        k.clone(),
                        str_list(Some(val), &format!("{ctx}.disable.{k}"))?,
                    );
                }
            }
            ownership.push(Ownership {
                feature: str_field(o, "feature", &ctx)?,
                owner: str_field(o, "owner", &ctx)?,
                why: opt_str(o, "why"),
                disable,
                protect: str_list(o.get("protect"), &format!("{ctx}.protect"))?,
            });
        }
    }

    let mut routes = Vec::new();
    if let Some(list) = v.get("routes") {
        for (i, r) in list
            .as_array()
            .ok_or("\"routes\" must be a list")?
            .iter()
            .enumerate()
        {
            let ctx = format!("routes[{i}]");
            known_keys(
                r,
                &[
                    "question",
                    "tool",
                    "also",
                    "phrases",
                    "how",
                    "do_not_use_for",
                    "route_to",
                ],
                &ctx,
            )?;
            let route_to = match r.get("route_to") {
                None => String::new(),
                Some(_) => str_field(r, "route_to", &ctx)?,
            };
            let mut do_not_use_for = Vec::new();
            if let Some(neg) = r.get("do_not_use_for") {
                let items = neg
                    .as_array()
                    .ok_or_else(|| format!("{ctx}.do_not_use_for: list expected"))?;
                for (j, item) in items.iter().enumerate() {
                    let ictx = format!("{ctx}.do_not_use_for[{j}]");
                    match item {
                        Value::Str(s) if !s.trim().is_empty() => {
                            do_not_use_for.push(NegativeTrigger {
                                pattern: s.trim().to_string(),
                                route_to: route_to.clone(),
                            });
                        }
                        Value::Str(_) => {
                            return Err(format!("{ictx}: pattern must be non-empty"));
                        }
                        _ => {
                            known_keys(item, &["pattern", "route_to"], &ictx)?;
                            let pat = str_field(item, "pattern", &ictx)?;
                            if pat.trim().is_empty() {
                                return Err(format!("{ictx}.pattern: must be non-empty"));
                            }
                            let target = match item.get("route_to") {
                                None => route_to.clone(),
                                Some(_) => str_field(item, "route_to", &ictx)?,
                            };
                            do_not_use_for.push(NegativeTrigger {
                                pattern: pat.trim().to_string(),
                                route_to: target,
                            });
                        }
                    }
                }
            }
            routes.push(Route {
                question: str_field(r, "question", &ctx)?,
                tool: str_field(r, "tool", &ctx)?,
                also: str_list(r.get("also"), &format!("{ctx}.also"))?,
                phrases: str_list(r.get("phrases"), &format!("{ctx}.phrases"))?,
                how: match r.get("how") {
                    None => String::new(),
                    Some(_) => str_field(r, "how", &ctx)?,
                },
                do_not_use_for,
                route_to,
            });
        }
    }

    let mut profiles = BTreeMap::new();
    if let Some(obj) = v.get("profiles") {
        for (name, by_backend) in obj.as_object().ok_or("\"profiles\" must be an object")? {
            let mut map = BTreeMap::new();
            for (b, list) in by_backend
                .as_object()
                .ok_or_else(|| format!("profiles.{name}: object expected"))?
            {
                map.insert(
                    b.clone(),
                    parse_trims(list, &format!("profiles.{name}.{b}"))?,
                );
            }
            profiles.insert(name.clone(), map);
        }
    }
    let profile = match v.get("profile") {
        None => "full".to_string(),
        Some(p) => p
            .as_str()
            .ok_or("\"profile\" must be a string")?
            .to_string(),
    };

    let mut stores = Vec::new();
    if let Some(list) = v.get("stores") {
        for (i, st) in list
            .as_array()
            .ok_or("\"stores\" must be a list")?
            .iter()
            .enumerate()
        {
            let ctx = format!("stores[{i}]");
            known_keys(st, &["tool", "dir", "env", "init", "save_hint"], &ctx)?;
            stores.push(StoreSpec {
                tool: str_field(st, "tool", &ctx)?,
                dir: str_field(st, "dir", &ctx)?,
                env: opt_str(st, "env"),
                init: str_list(st.get("init"), &format!("{ctx}.init"))?,
                save_hint: opt_str(st, "save_hint"),
            });
        }
    }
    let mut brief_sections = Vec::new();
    if let Some(list) = v.get("brief_sections") {
        for (i, sec) in list
            .as_array()
            .ok_or("\"brief_sections\" must be a list")?
            .iter()
            .enumerate()
        {
            let ctx = format!("brief_sections[{i}]");
            known_keys(
                sec,
                &[
                    "name",
                    "parse",
                    "command",
                    "args",
                    "weight",
                    "heading",
                    "only_if_exists",
                    "only_if_store",
                    "tool",
                ],
                &ctx,
            )?;
            brief_sections.push(SectionSpec {
                name: str_field(sec, "name", &ctx)?,
                parse: str_field(sec, "parse", &ctx)?,
                command: opt_str(sec, "command"),
                args: str_list(sec.get("args"), &format!("{ctx}.args"))?,
                weight: int_in(sec, "weight", 10, 0, 1000, &ctx)? as usize,
                heading: opt_str(sec, "heading"),
                only_if_exists: opt_str(sec, "only_if_exists"),
                only_if_store: opt_str(sec, "only_if_store"),
                tool: match opt_str(sec, "tool") {
                    t if t.is_empty() => str_field(sec, "name", &ctx)?,
                    t => t,
                },
            });
        }
    }

    Ok(Config {
        main_agent,
        brief,
        backends,
        ownership,
        routes,
        profile,
        profiles,
        stores,
        brief_sections,
        git_exclude: {
            let list = str_list(v.get("git_exclude"), "git_exclude")?;
            for n in &list {
                let bare = n.trim_end_matches('/');
                if bare.is_empty()
                    || bare.contains(['/', '\\', '*', '!', '\n'])
                    || bare == "."
                    || bare == ".."
                {
                    return Err(format!("git_exclude: {n:?} is not a plain folder name"));
                }
            }
            list
        },
        templates: templates(v.get("templates"))?,
        server_name: match v.get("server_name") {
            None => "mem-harness".to_string(),
            Some(s) => {
                let s = s.as_str().ok_or("\"server_name\" must be a string")?;
                if s.is_empty()
                    || !s
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
                {
                    return Err(format!(
                        "server_name {s:?}: letters, digits, '-' and '_' only"
                    ));
                }
                s.to_string()
            }
        },
        listed_tools: listed_tools(v.get("listed_tools"))?,
        listed_curated: matches!(v.get("listed_tools"), Some(Value::Str(s)) if s == "curated"),
        source: _source.to_string(),
        idle_reap_s: int_in(v, "idle_reap_s", 600, 0, 86_400, "config")?,
        host: match v.get("host") {
            None | Some(Value::Null) => None,
            Some(h) => {
                let s = h.as_str().ok_or("\"host\" must be a string")?;
                Some(crate::HostKind::parse(s).ok_or_else(|| {
                    format!("host {s:?}: expected \"agy\", \"claude\" or \"generic\"")
                })?)
            }
        },
    })
}
