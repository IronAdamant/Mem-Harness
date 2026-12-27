//! PreToolUse JSON validation and file/patch/MultiEdit path extraction
//! extracted from [`super::hub`] for modularity (`<500` exec LOC).

use mh_core::project;
use mh_json::Value;

fn expand_tilde(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(h) = mh_sys::os_home_dir().or_else(project::home) {
            return format!("{}/{rest}", h.to_string_lossy());
        }
    }
    raw.to_string()
}

/// Returns `true` when `stdin` parses as a structurally valid `PreToolUse`
/// JSON object for the active host (`is_agy`), rejecting malformed/swapped
/// `toolCall`/`tool_name`/`args`/`tool_input` types fail-closed (`C1-CB-1`, `C2-CB-4`).
pub fn is_valid_pre_tool_json_for(stdin: &str, is_agy: bool) -> bool {
    let Ok(v) = mh_json::parse(stdin.trim()) else {
        return false;
    };
    if v.as_object().is_none() {
        return false;
    }
    if is_agy {
        let Some(tc) = v.get("toolCall").filter(|t| t.as_object().is_some()) else {
            return false;
        };
        let has_name = tc
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        has_name && crate::gates::parse_tool_args_object(tc.get("args")).is_ok()
    } else {
        let has_name = v
            .get("tool_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        has_name && crate::gates::parse_tool_args_object(v.get("tool_input")).is_ok()
    }
}

/// Returns `true` when `stdin` parses as a valid `PreToolUse` JSON object
/// (auto-detecting AGY vs Claude payloads, `C1-CB-1`, `C2-CB-4`).
pub fn is_valid_pre_tool_json(stdin: &str) -> bool {
    is_valid_pre_tool_json_for(stdin, crate::agy::is_agy_payload(stdin))
}

pub(super) fn find_all_args_ci<'a>(
    input: Option<&'a Value>,
    wanted_lower: &[&str],
) -> Vec<&'a str> {
    let Some(pairs) = input.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, val) in pairs {
        let kn = crate::gates::normalize_tool_name(k);
        if wanted_lower.iter().any(|wanted| {
            k.eq_ignore_ascii_case(wanted) || kn == crate::gates::normalize_tool_name(wanted)
        }) {
            if let Some(s) = val.as_str().filter(|s| !s.trim().is_empty()) {
                out.push(s);
            }
        }
    }
    out
}

fn push_unique_path(raw: &str, out: &mut Vec<String>) {
    let p = expand_tilde(&crate::gates::unquote_json_str(raw));
    if !p.is_empty() && !out.contains(&p) {
        out.push(p);
    }
}

fn extract_patch_body_paths(patch: &str, out: &mut Vec<String>) {
    for line in patch.lines() {
        let t = line.trim();
        let (cand, is_unified) = if let Some(r) = t
            .strip_prefix("*** Update File:")
            .or_else(|| t.strip_prefix("*** Delete File:"))
            .or_else(|| t.strip_prefix("*** Add File:"))
            .or_else(|| t.strip_prefix("*** Move to:"))
            .or_else(|| t.strip_prefix("rename from "))
            .or_else(|| t.strip_prefix("rename to "))
            .or_else(|| t.strip_prefix("copy from "))
            .or_else(|| t.strip_prefix("copy to "))
        {
            (Some(r), false)
        } else if let Some(r) = t.strip_prefix("+++ ").or_else(|| t.strip_prefix("--- ")) {
            (Some(r), true)
        } else if let Some(rest) = t.strip_prefix("diff --git ") {
            for tok in rest.split_whitespace() {
                let clean = tok
                    .trim_matches('"')
                    .strip_prefix("a/")
                    .or_else(|| tok.trim_matches('"').strip_prefix("b/"))
                    .unwrap_or(tok.trim_matches('"'));
                if !clean.is_empty() && clean != "/dev/null" {
                    let expanded = expand_tilde(clean);
                    if !out.contains(&expanded) {
                        out.push(expanded);
                    }
                }
            }
            (None, false)
        } else {
            (None, false)
        };
        if let Some(raw) = cand {
            // C2-RT-7: split unified diff headers on TAB (`+++ b/path\t2026-01-01`)
            // and strip optional `a/` / `b/` prefixes after trimming quotes.
            let before_tab = raw
                .split('\t')
                .next()
                .unwrap_or(raw)
                .trim()
                .trim_matches('"');
            let clean = if is_unified {
                before_tab
                    .strip_prefix("b/")
                    .or_else(|| before_tab.strip_prefix("a/"))
                    .unwrap_or(before_tab)
            } else {
                before_tab
            };
            if !clean.is_empty() && clean != "/dev/null" {
                let expanded = expand_tilde(clean);
                if !out.contains(&expanded) {
                    out.push(expanded);
                }
            }
        }
    }
}

pub(super) fn extract_edit_paths(tool: &str, input: Option<&Value>) -> Vec<String> {
    let mut paths = Vec::new();
    const KEYS: &[&str] = &[
        "file_path",
        "filepath",
        "notebook_path",
        "notebookpath",
        "path",
        "absolute_path",
        "absolutepath",
        "target_file",
        "targetfile",
        "source",
        "src",
        "destination",
        "dest",
        "dst",
        "old_path",
        "oldpath",
        "new_path",
        "newpath",
        "from",
        "to",
    ];
    let collect_all_path_keys = |obj_val: Option<&Value>, out: &mut Vec<String>| {
        let Some(pairs) = obj_val.and_then(Value::as_object) else {
            return;
        };
        for (k, val) in pairs {
            let kn = crate::gates::normalize_tool_name(k);
            if KEYS.iter().any(|want| {
                k.eq_ignore_ascii_case(want) || kn == crate::gates::normalize_tool_name(want)
            }) {
                if let Some(s) = val.as_str() {
                    push_unique_path(s, out);
                }
            }
        }
    };
    collect_all_path_keys(input, &mut paths);
    // C2-RT-7: inspect per-item `edits[].file_path` / `filePath` / `path` on MultiEdit
    // and multi-file edit tools (handling stringified JSON edit items as well).
    if let Some(pairs) = input.and_then(Value::as_object) {
        for (k, val) in pairs {
            let norm_k = crate::gates::normalize_tool_name(k);
            if matches!(
                norm_k.as_str(),
                "edits" | "changes" | "operations" | "files"
            ) {
                let parsed_arr = match val {
                    Value::Array(items) => Some(items.clone()),
                    Value::Str(s) => mh_json::parse(s.trim()).ok().and_then(|v| match v {
                        Value::Array(items) => Some(items),
                        _ => None,
                    }),
                    _ => None,
                };
                if let Some(items) = parsed_arr {
                    for item in &items {
                        let resolved = crate::gates::parse_tool_args_object(Some(item)).ok();
                        let obj_ref = resolved.as_ref().or(Some(item));
                        collect_all_path_keys(obj_ref, &mut paths);
                    }
                }
            }
        }
    }
    let norm = crate::gates::normalize_tool_name(tool);
    if norm == "apply_patch" {
        if let Some(pairs) = input.and_then(Value::as_object) {
            for (k, val) in pairs {
                let norm_k = crate::gates::normalize_tool_name(k);
                if matches!(
                    norm_k.as_str(),
                    "patch"
                        | "patchtext"
                        | "patch_text"
                        | "patchcontent"
                        | "patch_content"
                        | "diff"
                        | "input"
                        | "content"
                        | "text"
                ) {
                    if let Some(body) = val.as_str() {
                        extract_patch_body_paths(body, &mut paths);
                    }
                }
            }
        }
    }
    paths
}
