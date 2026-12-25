//! Composite facade tools promoted into AGY's top-level `listed_tools` menu.
//!
//! Each facade fans out over the installed backends for a high-level engineering
//! workflow, gracefully skipping any uninstalled or disabled backend, and shapes
//! its default (`verbose: false`) response strictly under `2 KB` using embedded
//! `Velum` compaction (`mh_core::velum::compact::shape_json_object`).
//!
//! - `harness_code_impact` (`stele` + `wikifier` + `atlas` + `limes`)
//! - `harness_verify_diff` (`chisel` + `probatio` + `adsertio` + `certum` + `bilanx`)
//! - `harness_remember` (`relatum` + `libellus` + `mnema` + `praxis`)
//! - `harness_recall` (`relatum` + `libellus` + `mnema` + `praxis` + `adsertio`)
//!
//! The 5th composite facade, `harness_brief`, is registered by `mem-harness` as
//! a native tool alongside CLI `mem-harness brief --repo <path> --markdown`.

pub mod code_impact;
pub mod recall;
pub mod remember;
pub mod verify_diff;

use crate::catalog::Target;
use mh_core::velum::compact::{shape_json_object, CompactConfig};
use mh_json::Value;

pub const CODE_IMPACT_TOOL: &str = "harness_code_impact";
pub const VERIFY_DIFF_TOOL: &str = "harness_verify_diff";
pub const REMEMBER_TOOL: &str = "harness_remember";
pub const RECALL_TOOL: &str = "harness_recall";

/// Default compact output byte budget for every composite facade (`< 2 KB`).
pub const FACADE_COMPACT_BYTES: usize = 1900;

/// Outcome of calling one underlying backend tool from a composite facade.
#[derive(Clone, Debug)]
pub enum CallOutcome {
    Ok(Value),
    Skipped(String),
    Error(String),
}

/// Callback supplied by `server.rs` allowing facades to invoke any backend tool
/// (triggering lazy-spawn for installed backends and skipping uninstalled ones).
pub type BackendInvoker<'a> = dyn Fn(&str, Value) -> CallOutcome + 'a;

/// Built-in MCP tool definitions for the 4 proxy composite facades.
pub fn builtin_defs() -> Vec<(Value, Target)> {
    vec![
        (code_impact::def(), Target::CodeImpact),
        (verify_diff::def(), Target::VerifyDiff),
        (remember::def(), Target::Remember),
        (recall::def(), Target::Recall),
    ]
}

/// Format a facade text field: return the full text when `verbose` is true, or
/// a useful truncated prefix via `mh_core::text::summary` when compact (never
/// replacing the whole string with `"(too long to show; verbose: true gives it)"`,
/// `C1-E2E-8` / `C1-CB-8`).
pub fn format_snippet(s: &str, max: usize, verbose: bool) -> String {
    if verbose {
        s.to_string()
    } else {
        mh_core::text::summary(s, max)
    }
}

/// Sanitize (defang prompt sentinels + redact high-confidence secrets,
/// `C1-RT-11` / `C1-RT-12`) and compact a facade JSON object to `<2 KB` unless
/// `verbose: true` is requested.
pub fn shape_facade(v: Value, verbose: bool, hint: &str) -> Value {
    let v = mh_core::redact::sanitize_json_strings(v);
    if verbose {
        return v;
    }
    let Ok(jv) = mh_core::velum::json::JsonValue::parse(&v.to_json()) else {
        return v;
    };
    let shaped = shape_json_object(
        jv,
        &CompactConfig::compact(FACADE_COMPACT_BYTES).with_hint(hint),
    );
    mh_json::parse(&shaped.value.to_json_string()).unwrap_or(v)
}

/// Propagate optional `project_root` (and operator-only `allow_home_root`)
/// routing fields into an underlying backend call's arguments object.
pub fn attach_route(mut args: Value, root: Option<&str>, allow_home: bool) -> Value {
    if let Some(r) = root.filter(|s| !s.trim().is_empty()) {
        args.set("project_root", Value::str(r));
    }
    if allow_home {
        args.set("allow_home_root", Value::Bool(true));
    }
    args
}

/// Common routing + verbosity schema properties shared by every facade.
pub fn common_schema_props() -> Vec<(&'static str, Value)> {
    vec![
        (
            "project_root",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str("Target git repository/worktree root (refuses $HOME, system dirs, and external non-git dirs)."),
                ),
            ]),
        ),
        (
            "verbose",
            Value::obj(vec![
                ("type", Value::str("boolean")),
                ("description", Value::str("Return full untruncated backend details (default false, <2 KB compact).")),
            ]),
        ),
    ]
}
