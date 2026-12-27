//! Tool-call unwrapping, Chisel observation recording, and verification-contract
//! persistence extracted from [`crate::gates`] (MR1-27 modularity split).

use crate::brief::Runner;
use crate::verdict::{self, Ctx};
use mh_core::contract::VerificationContract;
use mh_json::Value;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const PROJECT_CONTRACT_FILE: &str = ".swarmwork/verification_contract.json";
const HARNESS_CONTRACT_FILE: &str = "verification_contract.json";

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn unquote_json_str(s: &str) -> String {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        if let Ok(Value::Str(inner)) = mh_json::parse(t) {
            return inner;
        }
    }
    t.to_string()
}

fn bare_tool_name(name: &str) -> String {
    let raw = name.trim();
    let tail = raw.rsplit("__").next().unwrap_or(raw);
    let tail = tail.rsplit(':').next().unwrap_or(tail);
    let norm = crate::gates::normalize_tool_name(tail);
    let n = norm.strip_prefix("mcp_mem_harness_").unwrap_or(&norm);
    // C1-RT-8 & MR2-L-2: normalize custom MCP prefixes, camelCase/PascalCase, and kebab-case.
    if n == "harness_call"
        || n.strip_suffix("harness_call")
            .is_some_and(|p| p.ends_with('_') || p.ends_with(':') || p.ends_with('/'))
    {
        return "harness_call".to_string();
    }
    if n == "call_mcp_tool"
        || n.strip_suffix("call_mcp_tool")
            .is_some_and(|p| p.ends_with('_') || p.ends_with(':') || p.ends_with('/'))
    {
        return "call_mcp_tool".to_string();
    }
    if n == "harness_measure"
        || n.strip_suffix("harness_measure")
            .is_some_and(|p| p.ends_with('_') || p.ends_with(':') || p.ends_with('/'))
    {
        return "harness_measure".to_string();
    }
    if n.starts_with("mcp_") {
        if let Some(pos) = n.find("_legatus_") {
            return n[pos + 1..].to_string();
        }
        if n.ends_with("_legatus") {
            return "legatus".to_string();
        }
    }
    n.to_string()
}

fn find_obj_field_norm_unique<'a>(
    obj: &'a Value,
    wanted_norm: &[&str],
) -> Result<Option<&'a Value>, String> {
    let Some(pairs) = obj.as_object() else {
        return Ok(None);
    };
    let mut matched_keys: Vec<&str> = Vec::new();
    let mut first_val: Option<&'a Value> = None;
    for (k, v) in pairs {
        let kn = crate::gates::normalize_tool_name(k);
        if wanted_norm
            .iter()
            .any(|want| k.eq_ignore_ascii_case(want) || kn == *want)
        {
            matched_keys.push(k.as_str());
            if first_val.is_none() {
                first_val = Some(v);
            }
        }
    }
    if matched_keys.len() > 1 {
        return Err(format!(
            "PreToolUse hook refused ambiguous duplicate/case-variant wrapper keys ({}) (fail-closed).",
            matched_keys.join(", ")
        ));
    }
    Ok(first_val)
}

fn parse_maybe_json(v: &Value) -> Value {
    if let Some(s) = v.as_str() {
        if let Ok(parsed) = mh_json::parse(s.trim()) {
            if let Some(s2) = parsed.as_str() {
                if let Ok(parsed2) = mh_json::parse(s2.trim()) {
                    return parsed2;
                }
            }
            return parsed;
        }
    }
    v.clone()
}

/// Unwrap wrapper tool calls (`harness_call`, `call_mcp_tool`, including camelCase/
/// PascalCase/kebab-case variants and case/separator-normalized argument keys) to
/// `(bare_name, inner_args)`. Fails closed with `Err` if wrapper nesting exceeds
/// 3 layers (`MR2-L-2`).
pub fn unwrap_tool_call_checked(v: &Value) -> Result<(String, Option<Value>), String> {
    let mut name = v
        .get("tool_name")
        .or_else(|| v.get("toolCall").and_then(|tc| tc.get("name")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut input = v
        .get("tool_input")
        .or_else(|| v.get("toolCall").and_then(|tc| tc.get("args")))
        .map(parse_maybe_json);

    for _ in 0..3 {
        let bare = bare_tool_name(&name);
        let keys: &[&str] = match bare.as_str() {
            "harness_call" => &["tool", "tool_name", "name"],
            "call_mcp_tool" => &["tool_name", "tool", "name"],
            _ => return Ok((bare, input)),
        };
        let Some(obj) = input.as_ref().filter(|i| i.as_object().is_some()) else {
            return Ok((bare, input));
        };
        let inner_name = find_obj_field_norm_unique(obj, keys)?
            .and_then(Value::as_str)
            .map(unquote_json_str)
            .filter(|s| !s.is_empty());
        let Some(next_name) = inner_name else {
            return Ok((bare, input));
        };
        let next_input =
            find_obj_field_norm_unique(obj, &["arguments", "args", "tool_input", "input"])?
                .filter(|val| !val.is_null())
                .map(parse_maybe_json);
        name = next_name;
        input = next_input;
    }
    let bare = bare_tool_name(&name);
    if matches!(bare.as_str(), "harness_call" | "call_mcp_tool") {
        return Err(
            "PreToolUse hook refused nested MCP tool wrapper exceeding maximum depth of 3 (fail-closed)."
                .into(),
        );
    }
    Ok((bare, input))
}

/// Unwrap wrapper tool calls (`harness_call`, `call_mcp_tool`) to `(bare_name, inner_args)`.
pub fn unwrap_tool_call(v: &Value) -> (String, Option<Value>) {
    unwrap_tool_call_checked(v).unwrap_or_else(|_| ("__wrapper_depth_exceeded__".to_string(), None))
}

fn extract_vc(p: &Value) -> Option<VerificationContract> {
    let body = p
        .get("result")
        .filter(|r| r.as_object().is_some())
        .unwrap_or(p);
    p.get("verification_contract")
        .or_else(|| body.get("verification_contract"))
        .and_then(VerificationContract::from_value)
}

fn record_chisel_observation(
    project: Option<&Path>,
    harness: Option<&Path>,
    bare: &str,
    args: Option<&Value>,
    p: &Value,
    now: u64,
    run: &Runner,
) {
    let fallback_harness = harness
        .is_none()
        .then(|| project.and_then(mh_core::inbox::harness_dir))
        .flatten();
    let eff_harness = harness.or(fallback_harness.as_deref());
    if let Some(h) = eff_harness {
        if let Some(vc) = extract_vc(p) {
            save_verification_contract(h, &vc);
        }
    }
    if let Some(proj) = project {
        let ctx = Ctx {
            project: proj,
            harness: eff_harness,
            run,
            now,
        };
        if bare == "chisel_runner_gate" {
            let _ = verdict::runner_gate::record_answer(&ctx, args, p);
        } else {
            let _ = verdict::record_answer(&ctx, args, p);
        }
    }
}

/// Observe a proxied MCP reply in `mh-proxy`: caches any Chisel verification
/// contract and records a per-diff verdict for `chisel_diff_impact` and
/// `chisel_runner_gate` (Idea 1.3).
pub fn observe_proxy_result(
    project: Option<&Path>,
    harness: Option<&Path>,
    tool: &str,
    args: Option<&Value>,
    is_err: bool,
    payload: Option<&Value>,
) {
    let bare = bare_tool_name(tool);
    if is_err || !matches!(bare.as_str(), "chisel_diff_impact" | "chisel_runner_gate") {
        return;
    }
    if let Some(p) = payload {
        record_chisel_observation(
            project,
            harness,
            &bare,
            args,
            p,
            now_secs(),
            &crate::run_command,
        );
    }
}

/// Observe a `PostToolUse` payload for `chisel_diff_impact` or
/// `chisel_runner_gate` (direct or wrapped).
pub fn observe_post_tool(
    project: &Path,
    harness: Option<&Path>,
    v: &Value,
    now: u64,
    run: &Runner,
) {
    let (bare, inner_input) = unwrap_tool_call(v);
    if !matches!(bare.as_str(), "chisel_diff_impact" | "chisel_runner_gate") {
        return;
    }
    let resp = v.get("tool_response").or_else(|| v.get("tool_result"));
    let is_err = v.get("is_error").and_then(Value::as_bool) == Some(true)
        || v.get("isError").and_then(Value::as_bool) == Some(true)
        || resp
            .and_then(|r| r.get("isError").or_else(|| r.get("is_error")))
            .and_then(Value::as_bool)
            == Some(true);
    if is_err {
        return;
    }
    let payload = resp.and_then(|r| {
        if let Some(sc) = r
            .get("structuredContent")
            .filter(|v| v.as_object().is_some())
        {
            Some(sc.clone())
        } else if r.as_object().is_some() && r.get("content").is_none() {
            Some(r.clone())
        } else if let Some(s) = r.as_str() {
            mh_json::parse(s.trim()).ok()
        } else {
            r.get("content")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
                .and_then(|s| mh_json::parse(s.trim()).ok())
        }
    });
    if let Some(p) = payload {
        record_chisel_observation(
            Some(project),
            harness,
            &bare,
            inner_input.as_ref(),
            &p,
            now,
            run,
        );
    }
}

/// Load a shared Chisel `verification_contract` from inline payload, project, or harness dir.
pub fn load_verification_contract(
    project: &Path,
    harness: Option<&Path>,
    inline: Option<&Value>,
) -> Option<VerificationContract> {
    if let Some(v) = inline {
        if let Some(vc) = v
            .get("verification_contract")
            .or_else(|| v.get("verificationContract"))
            .and_then(VerificationContract::from_value)
        {
            return Some(vc);
        }
    }
    let mut candidates = vec![project.join(PROJECT_CONTRACT_FILE)];
    if let Some(h) = harness {
        candidates.push(h.join(HARNESS_CONTRACT_FILE));
    }
    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(v) = mh_json::parse(text.trim()) {
                if let Some(vc) = VerificationContract::from_value(&v) {
                    return Some(vc);
                }
            }
        }
    }
    None
}

/// Save a shared `verification_contract` to `<harness>/verification_contract.json`.
pub fn save_verification_contract(harness: &Path, vc: &VerificationContract) {
    if std::fs::create_dir_all(harness).is_ok() {
        let _ = std::fs::write(
            harness.join(HARNESS_CONTRACT_FILE),
            vc.to_value().to_json() + "\n",
        );
    }
}
