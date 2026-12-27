//! `harness_verify_diff` composite facade
//! (`chisel` + `probatio` + `adsertio` + `certum` + `bilanx`).
//!
//! Chains `chisel_diff_impact` -> impacted test targets directly into
//! `probatio_mutate_diff`, checks `chisel_runner_gate`, inspects open
//! `adsertio_view` claims (`unverified`/`refuted`), and optionally queries
//! `certum_verify_diff` (`base`) and `bilanx_replay` / `bilanx_ready` when
//! installed — returning one compact `<2 KB` verdict.

use super::{
    attach_route, common_schema_props, format_snippet, shape_facade, BackendInvoker, CallOutcome,
    VERIFY_DIFF_TOOL,
};
use mh_json::Value;

pub fn def() -> Value {
    let mut props = vec![
        (
            "base_ref",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str(
                        "Git base ref/commit (e.g. HEAD~1 or main); default HEAD~1 (falls back to HEAD on single-commit repos).",
                    ),
                ),
            ]),
        ),
        (
            "worktree_root",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str("Optional linked worktree path to verify."),
                ),
            ]),
        ),
        (
            "run_mutation",
            Value::obj(vec![
                ("type", Value::str("boolean")),
                (
                    "description",
                    Value::str(
                        "Chain chisel-impacted tests into probatio_mutate_diff (default true).",
                    ),
                ),
            ]),
        ),
        (
            "estimate",
            Value::obj(vec![
                ("type", Value::str("boolean")),
                (
                    "description",
                    Value::str(
                        "Pass estimate: true to probatio_mutate_diff for fast dry-run sizing (default true).",
                    ),
                ),
            ]),
        ),
        (
            "include_bench",
            Value::obj(vec![
                ("type", Value::str("boolean")),
                (
                    "description",
                    Value::str(
                        "Also query bilanx_replay (with ref_cmd/target_cmd) or bilanx_ready if installed (default false).",
                    ),
                ),
            ]),
        ),
        (
            "ref_cmd",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str("Optional reference binary command for bilanx_replay."),
                ),
            ]),
        ),
        (
            "target_cmd",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str("Optional target binary command for bilanx_replay."),
                ),
            ]),
        ),
        (
            "compare",
            Value::obj(vec![
                ("type", Value::str("string")),
                (
                    "description",
                    Value::str("Optional bilanx_replay comparison mode: bytes | text-lf | canonical-json."),
                ),
            ]),
        ),
    ];
    props.extend(common_schema_props());
    Value::obj(vec![
        ("name", Value::str(VERIFY_DIFF_TOOL)),
        (
            "description",
            Value::str(
                "One-shot diff verification chaining chisel_diff_impact -> probatio_mutate_diff (with impacted tests), \
                 chisel_runner_gate, adsertio_view, plus optional certum_verify_diff & bilanx_replay/bilanx_ready. \
                 Params: base_ref?, worktree_root?, run_mutation?, estimate?, include_bench?, ref_cmd?, target_cmd?, compare?, project_root?, verbose?.",
            ),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                ("properties", Value::obj(props)),
            ]),
        ),
        ("annotations", Value::obj(vec![("readOnlyHint", Value::Bool(false))])),
    ])
}

fn push_test_names(arr: &[Value], out: &mut Vec<String>) {
    for item in arr {
        let name = item
            .as_str()
            .or_else(|| item.get("test_id").and_then(Value::as_str))
            .or_else(|| item.get("name").and_then(Value::as_str))
            .or_else(|| item.get("test").and_then(Value::as_str))
            .or_else(|| item.get("id").and_then(Value::as_str));
        if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
            if !out.iter().any(|x| x == n) {
                out.push(n.to_string());
            }
        }
    }
}

/// Extract impacted test names from a `chisel_diff_impact` payload so they can
/// be chained straight into `probatio_mutate_diff`.
///
/// Supports Chisel's live MCP response shapes (`{"result": {"items": [{"test_id": ...}], "guards": [...]}}`,
/// top-level `items`/`guards`, or bare arrays) as well as legacy `impacted_tests`/`tests`/`affected_tests`.
pub fn extract_impacted_tests(chisel_payload: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let containers = [Some(chisel_payload), chisel_payload.get("result")];
    for container in containers.into_iter().flatten() {
        if let Some(arr) = container.as_array() {
            push_test_names(arr, &mut out);
        }
        for key in [
            "items",
            "guards",
            "impacted_tests",
            "tests",
            "affected_tests",
        ] {
            if let Some(arr) = container.get(key).and_then(Value::as_array) {
                push_test_names(arr, &mut out);
            }
        }
    }
    out.truncate(20);
    out
}

fn non_empty_arg(args: &Value, key: &str) -> Option<Value> {
    match args.get(key) {
        Some(Value::Str(s)) if !s.trim().is_empty() => Some(Value::str(s.trim())),
        Some(Value::Array(a)) if !a.is_empty() => Some(Value::Array(a.clone())),
        _ => None,
    }
}

fn with_verbose(mut args: Value, verbose: bool) -> Value {
    if verbose {
        args.set("verbose", Value::Bool(true));
    }
    args
}

fn git_rev_exists(git: &std::path::Path, dir: &std::path::Path, rev: &str) -> bool {
    let mut cmd = std::process::Command::new(git);
    mh_core::git_exec::scrub_git_env(&mut cmd);
    cmd.args(mh_core::git_exec::hardened_git_args(&[
        "--no-optional-locks",
        "rev-parse",
        "--verify",
        "--quiet",
        rev,
    ]))
    .current_dir(dir)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    cmd.status().is_ok_and(|st| st.success())
}

/// Resolve the default `base_ref` when omitted: `"HEAD~1"` when that parent
/// commit exists in `root`, falling back to `"HEAD"` on single-commit repos so
/// `chisel_diff_impact`, `probatio_mutate_diff`, and `certum_verify_diff` do
/// not all fail with `unknown revision HEAD~1`.
fn default_base_ref(root: Option<&str>) -> &'static str {
    let Some(dir) = root.map(std::path::Path::new).filter(|p| p.is_dir()) else {
        return "HEAD~1";
    };
    let Some(git) = mh_core::git_exec::find_trusted_git() else {
        return "HEAD~1";
    };
    if git_rev_exists(&git, dir, "HEAD~1") {
        "HEAD~1"
    } else if git_rev_exists(&git, dir, "HEAD") {
        "HEAD"
    } else {
        "HEAD~1"
    }
}

#[cfg(test)]
pub fn run(
    args: &Value,
    route_root: Option<&str>,
    allow_home: bool,
    call: &BackendInvoker<'_>,
) -> Result<Value, String> {
    let cfg = route_root
        .and_then(|r| mh_core::Config::load(std::path::Path::new(r)).ok())
        .unwrap_or_else(mh_core::Config::builtin);
    run_with_cfg(&cfg, args, route_root, allow_home, call)
}

pub fn run_with_cfg(
    cfg: &mh_core::Config,
    args: &Value,
    route_root: Option<&str>,
    allow_home: bool,
    call: &BackendInvoker<'_>,
) -> Result<Value, String> {
    let validated_worktree: Option<String> =
        match args.get("worktree_root").filter(|v| !v.is_null()) {
            Some(v) => {
                let wt = v
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "invalid worktree_root: must be a non-empty path string".to_string()
                    })?;
                let checked = crate::router::validate_mcp_root(
                    wt,
                    route_root.map(std::path::Path::new),
                    allow_home,
                )?;
                Some(checked.to_string_lossy().into_owned())
            }
            None => route_root.map(str::to_string),
        };
    let worktree = validated_worktree.as_deref();
    let effective_root = worktree.or(route_root);
    let base_ref = args
        .get("base_ref")
        .or_else(|| args.get("ref"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_base_ref(effective_root));
    if base_ref.starts_with('-')
        || base_ref
            .split("..")
            .any(|part| part.trim_start_matches('.').starts_with('-'))
        || base_ref.contains("....")
        || base_ref
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        let shown = mh_core::text::summary(base_ref, 256);
        return Err(format!(
            "invalid base_ref {shown:?}: git ref cannot start with '-' or contain whitespace/control characters"
        ));
    }
    let run_mutation = args
        .get("run_mutation")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let estimate = args
        .get("estimate")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    {
        let proj_path = effective_root
            .map(std::path::Path::new)
            .unwrap_or_else(|| std::path::Path::new("."));
        let harness_dir =
            effective_root.and_then(|r| mh_core::inbox::harness_dir(std::path::Path::new(r)));
        if let Some(reason) = mh_hooks::hub::bilanx_cmd_denial(
            cfg,
            proj_path,
            std::path::Path::new(""),
            args,
            harness_dir.as_deref(),
            mh_core::is_subagent_env(),
        ) {
            return Err(reason);
        }
    }
    let ref_cmd = non_empty_arg(args, "ref_cmd");
    let target_cmd = non_empty_arg(args, "target_cmd");
    let include_bench = args
        .get("include_bench")
        .and_then(Value::as_bool)
        .unwrap_or(ref_cmd.is_some() && target_cmd.is_some());
    let verbose = args
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut checks = Value::obj(vec![]);
    let mut skipped: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut impacted_tests: Vec<String> = Vec::new();
    let mut chisel_payload: Option<Value> = None;

    // 1. Chisel diff impact (captures impacted tests for Probatio chaining).
    let mut diff_args = Value::obj(vec![("ref", Value::str(base_ref))]);
    if let Some(wt) = worktree {
        diff_args.set("worktree_root", Value::str(wt));
    }
    let mut chisel_blockers: Vec<Value> = Vec::new();
    match call(
        "chisel_diff_impact",
        attach_route(with_verbose(diff_args, verbose), effective_root, allow_home),
    ) {
        CallOutcome::Ok(v) => {
            impacted_tests = extract_impacted_tests(&v);
            chisel_payload = Some(v.clone());
            let body = v
                .get("result")
                .filter(|r| r.as_object().is_some())
                .unwrap_or(&v);
            if let Some(supps) = body
                .get("suppressions")
                .or_else(|| v.get("suppressions"))
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty())
            {
                chisel_blockers.push(Value::obj(vec![
                    ("kind", Value::str("suppressions")),
                    ("count", Value::int(supps.len() as i64)),
                    ("first", supps[0].clone()),
                ]));
            }
            if let Some(ledger) = body
                .get("tool_ledger")
                .or_else(|| v.get("tool_ledger"))
                .and_then(Value::as_array)
            {
                for entry in ledger {
                    let st = entry.get("status").and_then(Value::as_str).unwrap_or("");
                    if st.eq_ignore_ascii_case("FAIL") || st.eq_ignore_ascii_case("ERROR") {
                        chisel_blockers.push(entry.clone());
                    }
                }
            }
            checks.set("chisel_diff_impact", v);
        }
        CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
            ("backend", Value::str("chisel")),
            ("reason", Value::str(why)),
        ])),
        CallOutcome::Error(why) => errors.push(Value::obj(vec![
            ("backend", Value::str("chisel")),
            ("error", Value::str(format_snippet(&why, 180, verbose))),
        ])),
    }

    // 2. Chisel runner-gate P0 check (optional on older Chisel builds).
    let rg_args = attach_route(
        with_verbose(Value::obj(vec![]), verbose),
        effective_root,
        allow_home,
    );
    match call("chisel_runner_gate", rg_args) {
        CallOutcome::Ok(v) => checks.set("chisel_runner_gate", v),
        CallOutcome::Skipped(_) => {}
        CallOutcome::Error(why) => errors.push(Value::obj(vec![
            ("backend", Value::str("chisel_runner_gate")),
            ("error", Value::str(format_snippet(&why, 180, verbose))),
        ])),
    }

    // 3. Probatio mutate_diff chained with chisel-impacted tests.
    let chisel_no_changes = chisel_payload
        .as_ref()
        .and_then(|cp| {
            cp.get("result")
                .and_then(|r| r.get("status"))
                .or_else(|| cp.get("status"))
        })
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("no_changes"));
    if run_mutation && chisel_no_changes {
        skipped.push(Value::obj(vec![
            ("backend", Value::str("probatio")),
            ("reason", Value::str("no changes in diff")),
        ]));
    } else if run_mutation {
        let since = if base_ref.contains("..") || base_ref == "HEAD" {
            base_ref.to_string()
        } else {
            format!("{base_ref}...HEAD")
        };
        let mut p_args = Value::obj(vec![
            ("since", Value::str(since)),
            ("estimate", Value::Bool(estimate)),
        ]);
        if let Some(wt) = worktree {
            p_args.set("worktree_root", Value::str(wt));
        }
        if !impacted_tests.is_empty() {
            p_args.set(
                "tests_from_chisel",
                Value::Array(impacted_tests.iter().cloned().map(Value::str).collect()),
            );
        }
        if let Some(cp) = chisel_payload {
            p_args.set("chisel_impact_json", cp);
        }
        match call(
            "probatio_mutate_diff",
            attach_route(with_verbose(p_args, verbose), effective_root, allow_home),
        ) {
            CallOutcome::Ok(v) => checks.set("probatio_mutate_diff", v),
            CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
                ("backend", Value::str("probatio")),
                ("reason", Value::str(why)),
            ])),
            CallOutcome::Error(why) => errors.push(Value::obj(vec![
                ("backend", Value::str("probatio")),
                ("error", Value::str(format_snippet(&why, 180, verbose))),
            ])),
        }
    }

    // 4. Adsertio open/refuted claims via `adsertio_view`.
    match call(
        "adsertio_view",
        attach_route(
            Value::obj(vec![
                (
                    "states",
                    Value::Array(vec![Value::str("unverified"), Value::str("refuted")]),
                ),
                ("compact", Value::Bool(!verbose)),
            ]),
            effective_root,
            allow_home,
        ),
    ) {
        CallOutcome::Ok(v) => checks.set("adsertio_view", v),
        CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
            ("backend", Value::str("adsertio")),
            ("reason", Value::str(why)),
        ])),
        CallOutcome::Error(why) => errors.push(Value::obj(vec![
            ("backend", Value::str("adsertio")),
            ("error", Value::str(format_snippet(&why, 180, verbose))),
        ])),
    }

    // 5. Certum formal/diff verification (`base`, matching Certum's MCP schema).
    match call(
        "certum_verify_diff",
        attach_route(
            with_verbose(Value::obj(vec![("base", Value::str(base_ref))]), verbose),
            effective_root,
            allow_home,
        ),
    ) {
        CallOutcome::Ok(v) => checks.set("certum", v),
        CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
            ("backend", Value::str("certum")),
            ("reason", Value::str(why)),
        ])),
        CallOutcome::Error(why) => errors.push(Value::obj(vec![
            ("backend", Value::str("certum")),
            ("error", Value::str(format_snippet(&why, 180, verbose))),
        ])),
    }

    // 6. Bilanx differential oracle replay (with commands) or corpus health check.
    if include_bench {
        let (bilanx_tool, bilanx_args) = match (ref_cmd, target_cmd) {
            (Some(rc), Some(tc)) => {
                let mut a = Value::obj(vec![("ref_cmd", rc), ("target_cmd", tc)]);
                if let Some(cmp) = args
                    .get("compare")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    a.set("compare", Value::str(cmp));
                }
                ("bilanx_replay", a)
            }
            _ => ("bilanx_ready", Value::obj(vec![])),
        };
        match call(
            bilanx_tool,
            attach_route(
                with_verbose(bilanx_args, verbose),
                effective_root,
                allow_home,
            ),
        ) {
            CallOutcome::Ok(v) => checks.set("bilanx", v),
            CallOutcome::Skipped(why) => skipped.push(Value::obj(vec![
                ("backend", Value::str("bilanx")),
                ("reason", Value::str(why)),
            ])),
            CallOutcome::Error(why) => errors.push(Value::obj(vec![
                ("backend", Value::str("bilanx")),
                ("error", Value::str(format_snippet(&why, 180, verbose))),
            ])),
        }
    }

    let mut out = Value::obj(vec![
        ("base_ref", Value::str(base_ref)),
        (
            "project_root",
            effective_root.map(Value::str).unwrap_or(Value::Null),
        ),
        (
            "chained_impacted_tests",
            Value::Array(impacted_tests.into_iter().map(Value::str).collect()),
        ),
    ]);
    if !chisel_blockers.is_empty() {
        out.set("gate_blockers", Value::Array(chisel_blockers));
    }
    out.set("checks", checks);
    if !skipped.is_empty() {
        out.set("skipped", Value::Array(skipped));
    }
    if !errors.is_empty() {
        out.set("errors", Value::Array(errors));
    }
    Ok(shape_facade(
        out,
        verbose,
        "Pass verbose: true for full chisel/probatio/adsertio/certum/bilanx payloads.",
    ))
}

#[cfg(test)]
#[path = "verify_diff_tests.rs"]
mod tests;
