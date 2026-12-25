use super::*;
use mh_json::Value;
use std::collections::BTreeMap;

pub(super) fn listed_tools(v: Option<&Value>) -> Result<Option<Vec<String>>, String> {
    let list = match v {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Str(s)) if s == "curated" => {
            return Ok(Some(
                CURATED_LISTED_TOOLS.iter().map(|t| t.to_string()).collect(),
            ))
        }
        some => str_list(some, "listed_tools")?,
    };
    if list.len() > LISTED_TOOLS_MAX {
        return Err(format!(
            "listed_tools: at most {LISTED_TOOLS_MAX} entries; use `<backend>_*` patterns"
        ));
    }
    for e in &list {
        if let Some(rest) = e.strip_prefix("mcp__") {
            let bare = rest.split_once("__").map_or(rest, |(_, t)| t);
            return Err(format!(
                "listed_tools: {e:?} is Claude Code's full name; write the tool's own name, {bare:?}"
            ));
        }
        let name = e.strip_suffix('*').unwrap_or(e);
        let ok = !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-');
        if !ok {
            return Err(format!(
                "listed_tools: {e:?} is not a tool name or a `<backend>_*` pattern; write it as `stele_find_references` or `stele_*`"
            ));
        }
    }
    Ok(Some(list))
}

/// One group or tool name, as the backends' `*_DISABLE` lists take them.
/// Commas, spaces and control characters would split or break the list.
pub(super) fn valid_trim(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// Reject keys of `v` not in `known` (`ctx` names the object).
pub(super) fn known_keys(v: &Value, known: &[&str], ctx: &str) -> Result<(), String> {
    if let Some(pairs) = v.as_object() {
        for (k, _) in pairs {
            if !known.contains(&k.as_str()) && k != "$comment" {
                return Err(format!(
                    "{ctx}: unknown key \"{k}\" (known: {})",
                    known.join(", ")
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn ready_spec(v: &Value, ctx: &str) -> Result<ReadySpec, String> {
    if v.as_object().is_none() {
        return Err(format!("{ctx}: object expected"));
    }
    known_keys(v, &["command", "since", "timeout_s"], ctx)?;
    let command = str_list(v.get("command"), &format!("{ctx}.command"))?;
    if command.first().is_none_or(|c| c.trim().is_empty()) {
        return Err(format!(
            "{ctx}.command: the program and its arguments expected"
        ));
    }
    Ok(ReadySpec {
        command,
        since: opt_str(v, "since"),
        timeout_s: int_in(v, "timeout_s", 5, 1, 60, ctx)?,
    })
}

pub(super) fn templates(v: Option<&Value>) -> Result<Templates, String> {
    let empty = Value::obj(vec![]);
    let v = v.unwrap_or(&empty);
    if v.as_object().is_none() {
        return Err("\"templates\" must be an object".into());
    }
    known_keys(
        v,
        &["plan_tokens", "handback_tokens", "texts", "roles"],
        "templates",
    )?;
    let mut roles = BTreeMap::new();
    if let Some(r) = v.get("roles") {
        for (kind, role) in r.as_object().ok_or("templates.roles: object expected")? {
            let role = role
                .as_str()
                .filter(|s| valid_template_name(s))
                .ok_or_else(|| {
                    format!("templates.roles.{kind}: a template kind (a-z, 0-9, '-', '_') expected")
                })?;
            if kind.trim().is_empty() || kind.len() > 64 {
                return Err(format!(
                    "templates.roles: agent type {kind:?}: 1 to 64 characters"
                ));
            }
            roles.insert(kind.clone(), role.to_string());
        }
    }
    let mut texts = BTreeMap::new();
    if let Some(t) = v.get("texts") {
        for (kind, lines) in t.as_object().ok_or("templates.texts: object expected")? {
            if !valid_template_name(kind) {
                return Err(format!(
                    "templates.texts: kind {kind:?}: use a-z, 0-9, '-' and '_'"
                ));
            }
            texts.insert(
                kind.clone(),
                str_list(Some(lines), &format!("templates.texts.{kind}"))?,
            );
        }
    }
    Ok(Templates {
        plan_tokens: int_in(v, "plan_tokens", 300_000, 1_000, 10_000_000, "templates")?,
        handback_tokens: int_in(
            v,
            "handback_tokens",
            350_000,
            1_000,
            10_000_000,
            "templates",
        )?,
        texts,
        roles,
    })
}

/// The `{name}` placeholders of a template line, in order.
pub fn placeholders(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { break };
        let name = &after[..close];
        if !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
        {
            out.push(name);
        }
        rest = &after[close + 1..];
    }
    out
}

/// An environment variable name: letters, digits and `_`, not starting with a digit.
pub(super) fn storage_spec(v: &Value, ctx: &str) -> Result<StorageSpec, String> {
    if v.as_object().is_none() {
        return Err(format!("{ctx}: object expected"));
    }
    known_keys(v, &["kind", "env", "arg"], ctx)?;
    let kind = opt_str(v, "kind");
    let kind = crate::storage::Kind::parse(&kind)
        .ok_or_else(|| format!("{ctx}.kind: \"cache\" or \"data\" expected, got {kind:?}"))?;
    let (env, arg) = (opt_str(v, "env"), opt_str(v, "arg"));
    match (env.is_empty(), arg.is_empty()) {
        (false, true) if valid_env_key(&env) => {}
        (false, true) => return Err(format!("{ctx}.env: {env:?} is not a variable name")),
        (true, false) if arg.starts_with('-') => {}
        (true, false) => return Err(format!("{ctx}.arg: a flag such as --storage-dir expected")),
        _ => return Err(format!("{ctx}: give one of env or arg")),
    }
    Ok(StorageSpec { kind, env, arg })
}

pub(super) fn valid_env_key(k: &str) -> bool {
    !k.is_empty()
        && !k.starts_with(|c: char| c.is_ascii_digit())
        && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

pub(super) fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub(super) fn valid_template_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
}

pub(super) fn str_field(v: &Value, key: &str, ctx: &str) -> Result<String, String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("{ctx}: \"{key}\" must be a string"))
}

/// Default memory-saving tools for the stop check (names after the last `__`).
pub const DEFAULT_SAVE_TOOLS: &[&str] = &[
    "relatum_new",
    "relatum_edit",
    "relatum_supersede",
    "libellus_note",
    "libellus_resolve",
    "libellus_plan",
    "libellus_promote",
    "adsertio_claim",
    "adsertio_attach",
];

/// Default file-editing tools for the stop check.
pub const DEFAULT_EDIT_TOOLS: &[&str] = &[
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "write_file",
    "edit_file",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
];

/// An integer field: absent gives `default`; present must be a whole
/// number in `min..=max`, never silently replaced.
pub(super) fn int_in(
    v: &Value,
    key: &str,
    default: u64,
    min: u64,
    max: u64,
    ctx: &str,
) -> Result<u64, String> {
    let Some(x) = v.get(key) else {
        return Ok(default);
    };
    let n = match x {
        Value::Num(t) if t.bytes().all(|c| c.is_ascii_digit()) => t.parse::<u64>().ok(),
        _ => None,
    };
    match n {
        Some(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(format!(
            "{ctx}.{key}: a whole number from {min} to {max} expected"
        )),
    }
}

pub(super) fn bool_or(v: &Value, key: &str, default: bool, ctx: &str) -> Result<bool, String> {
    match v.get(key) {
        None => Ok(default),
        Some(x) => x
            .as_bool()
            .ok_or_else(|| format!("{ctx}.{key}: true or false expected")),
    }
}

pub(super) fn opt_str(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

pub(super) fn str_list(v: Option<&Value>, ctx: &str) -> Result<Vec<String>, String> {
    match v {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| {
                i.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| format!("{ctx}: list of strings expected"))
            })
            .collect(),
        Some(_) => Err(format!("{ctx}: list of strings expected")),
    }
}

pub(super) fn parse_trims(list: &Value, ctx: &str) -> Result<Vec<Trim>, String> {
    let items = list
        .as_array()
        .ok_or_else(|| format!("{ctx}: list expected"))?;
    items
        .iter()
        .map(|d| match d {
            Value::Str(s) => Ok(Trim {
                what: s.clone(),
                why: String::new(),
            }),
            _ => {
                known_keys(d, &["what", "why"], ctx)?;
                Ok(Trim {
                    what: str_field(d, "what", ctx)?,
                    why: opt_str(d, "why"),
                })
            }
        })
        .collect()
}
