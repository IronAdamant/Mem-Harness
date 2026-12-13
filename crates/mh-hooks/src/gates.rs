//! Hard enforcement gates for Section 2.1.2, Bonus #2, and Two-Phase Closure:
//!
//! - **Disposed subagent tracking (`DISPOSED`)**: failed or timed-out subagent
//!   session IDs are permanently marked `DISPOSED` so failed sessions are never
//!   resumed (`IDEA-08`).
//! - **Mechanical critic short-circuit**: blocks critic/reviewer dispatch
//!   (`critic_invocations == 0`) while `Trammel`/`Chisel` mechanical gates are red.
//! - **Declared `write_set` tracking**: persists a subagent's declared `write_set`
//!   at `SubagentStart` and compares pre/post `snapshot.rs` deltas fail-closed at
//!   `SubagentStop` (catching shell writes missed by editor-only `PreToolUse`).
//! - **Shared Chisel `verification_contract`**: loads/saves Contract 5 JSON so
//!   `builder`, `runner`, and `critic`/`reviewer` cards receive the identical block.
//! - **Two-Phase Closure sequencing**: warns when derived index sync runs before
//!   Phase 1 atomic product commit (`IDEA-15`, `PA-03`).

use crate::brief::Runner;
use mh_core::contract::VerificationContract;
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Tool names used by hosts to dispatch or resume subagents.
pub const DISPATCH_TOOLS: &[&str] = &[
    "Agent",
    "Task",
    "invoke_subagent",
    "dispatch_subagent",
    "swarm",
    "SendMessage",
];

const GATES_FILE: &str = ".mechanical-gates.json";
const PROJECT_GATES_FILE: &str = ".swarmwork/mechanical_gates.json";
const PROJECT_CONTRACT_FILE: &str = ".swarmwork/verification_contract.json";
const HARNESS_CONTRACT_FILE: &str = "verification_contract.json";

fn clean(s: &str) -> String {
    s.chars()
        .take(100)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn session_key(session: &str) -> &str {
    let s = session.trim();
    if s.is_empty() {
        "default"
    } else {
        s
    }
}

fn disposed_file(state: &Path, session: &str, agent_id: &str) -> PathBuf {
    crate::quiet::session_dir(state, session_key(session))
        .join(format!("{}.disposed", clean(agent_id.trim())))
}

fn writeset_file(state: &Path, session: &str, agent_id: &str) -> PathBuf {
    crate::quiet::session_dir(state, session_key(session))
        .join(format!("{}.writeset", clean(agent_id.trim())))
}

/// Path storing a subagent's pre-run per-file scope snapshot inside `state`.
pub fn scope_baseline_file(state: &Path, session: &str, agent_id: &str) -> PathBuf {
    let key = if agent_id.trim().is_empty() {
        "subagent"
    } else {
        agent_id.trim()
    };
    crate::quiet::session_dir(state, session_key(session))
        .join(format!("{}.scope-snap", clean(key)))
}

fn gates_file(state: &Path, session: &str) -> PathBuf {
    crate::quiet::session_dir(state, session_key(session)).join(GATES_FILE)
}

// ---------- DISPOSED subagent tracking (IDEA-08) ----------

/// Mark `agent_id` permanently `DISPOSED` in `session` with `reason`.
pub fn mark_disposed(state: &Path, session: &str, agent_id: &str, reason: &str) {
    let id = agent_id.trim();
    if id.is_empty() {
        return;
    }
    let path = disposed_file(state, session, id);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let why = reason.trim();
    let body = if why.is_empty() {
        "DISPOSED\n".to_string()
    } else {
        format!("DISPOSED: {why}\n")
    };
    let _ = std::fs::write(&path, body);
}

/// If `agent_id` was marked `DISPOSED`, returns the recorded reason.
pub fn disposed_reason(state: &Path, session: &str, agent_id: &str) -> Option<String> {
    let id = agent_id.trim();
    if id.is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(disposed_file(state, session, id)).ok()?;
    let line = text.trim();
    if line.is_empty() {
        Some("DISPOSED".to_string())
    } else {
        Some(line.to_string())
    }
}

/// Returns a concise failure/timeout reason when a `SubagentStop` payload
/// indicates a failed, crashed, aborted, or timed-out subagent run.
pub fn failed_stop_reason(v: &Value) -> Option<String> {
    if v.get("failed").and_then(Value::as_bool) == Some(true) {
        return Some("failed=true".into());
    }
    if v.get("timed_out").and_then(Value::as_bool) == Some(true)
        || v.get("timedOut").and_then(Value::as_bool) == Some(true)
    {
        return Some("timed_out=true".into());
    }
    if let Some(code) = v
        .get("exit_code")
        .or_else(|| v.get("exitCode"))
        .and_then(Value::as_i64)
    {
        if code != 0 {
            return Some(format!("exit_code={code}"));
        }
    }
    for key in [
        "termination_reason",
        "terminationReason",
        "stop_reason",
        "stopReason",
        "status",
    ] {
        if let Some(raw) = v.get(key).and_then(Value::as_str).map(str::trim) {
            let low = raw.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "failed"
                    | "fail"
                    | "error"
                    | "timeout"
                    | "timed_out"
                    | "timedout"
                    | "crashed"
                    | "aborted"
                    | "max_turns"
                    | "tool_error"
                    | "killed"
            ) {
                return Some(format!("{key}={raw}"));
            }
        }
    }
    None
}

// ---------- Mechanical gate status & critic short-circuit ----------

/// Persist mechanical gate state (`red: true|false`) for `session`.
pub fn set_mechanical_gate(state: &Path, session: &str, source: &str, red: bool, reason: &str) {
    let path = gates_file(state, session);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let existing = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| mh_json::parse(s.trim()).ok());
    let invocations = existing
        .as_ref()
        .and_then(|v| v.get("critic_invocations"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let obj = Value::obj(vec![
        ("red", Value::Bool(red)),
        ("source", Value::str(source)),
        ("reason", Value::str(reason.trim())),
        ("critic_invocations", Value::int(invocations)),
    ]);
    let _ = std::fs::write(&path, obj.to_json() + "\n");
}

/// Increment the recorded `critic_invocations` counter for `session`.
pub fn note_critic_invocation(state: &Path, session: &str) {
    let path = gates_file(state, session);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut obj = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| mh_json::parse(s.trim()).ok())
        .filter(|v| v.as_object().is_some())
        .unwrap_or_else(|| {
            Value::obj(vec![
                ("red", Value::Bool(false)),
                ("source", Value::str("")),
                ("reason", Value::str("")),
                ("critic_invocations", Value::int(0)),
            ])
        });
    let n = obj
        .get("critic_invocations")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    obj.set("critic_invocations", Value::int(n + 1));
    let _ = std::fs::write(&path, obj.to_json() + "\n");
}

/// Current `critic_invocations` count for `session` (`0` when unset).
pub fn critic_invocations(state: &Path, session: &str) -> u64 {
    std::fs::read_to_string(gates_file(state, session))
        .ok()
        .and_then(|s| mh_json::parse(s.trim()).ok())
        .and_then(|v| v.get("critic_invocations").and_then(Value::as_i64))
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0)
}

fn read_red_from(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let v = mh_json::parse(text.trim()).ok()?;
    if v.get("red").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let src = v.get("source").and_then(Value::as_str).unwrap_or("gate");
    let why = v
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("mechanical gate failed");
    Some(format!("{src}: {why}"))
}

/// Returns `Some(reason)` when Trammel/Chisel mechanical gates are currently red
/// for `session` or `project`.
pub fn mechanical_gates_red(state: &Path, session: &str, project: &Path) -> Option<String> {
    read_red_from(&gates_file(state, session))
        .or_else(|| read_red_from(&project.join(PROJECT_GATES_FILE)))
}

/// Observe a `PostToolUse` payload for `trammel_verify_step`, `chisel_record_result`,
/// or `chisel_diff_impact`, updating the session's mechanical gate state and
/// caching any Chisel Contract 5 `verification_contract` into `harness`.
pub fn observe_post_tool(state: &Path, harness: Option<&Path>, v: &Value) {
    let raw_name = v.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let bare = raw_name.rsplit("__").next().unwrap_or(raw_name);
    if !matches!(
        bare,
        "trammel_verify_step" | "chisel_record_result" | "chisel_diff_impact"
    ) {
        return;
    }
    let session = v.get("session_id").and_then(Value::as_str).unwrap_or("");
    let resp = v.get("tool_response").or_else(|| v.get("tool_result"));
    let is_err = v.get("is_error").and_then(Value::as_bool) == Some(true)
        || v.get("isError").and_then(Value::as_bool) == Some(true)
        || resp
            .and_then(|r| r.get("isError").or_else(|| r.get("is_error")))
            .and_then(Value::as_bool)
            == Some(true);

    // Inspect JSON response payload if structured or JSON-in-text.
    let payload = resp.and_then(|r| {
        if r.as_object().is_some() && r.get("content").is_none() {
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

    if let Some(p) = &payload {
        if let (Some(h), Some(vc)) = (
            harness,
            p.get("verification_contract")
                .and_then(VerificationContract::from_value),
        ) {
            save_verification_contract(h, &vc);
        }
        if bare == "chisel_diff_impact" {
            let suppressions = p
                .get("suppressions")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            if suppressions > 0 {
                set_mechanical_gate(
                    state,
                    session,
                    bare,
                    true,
                    &format!("{suppressions} diff suppression(s) detected"),
                );
                return;
            }
        }
        let passed = p
            .get("passed")
            .or_else(|| p.get("ok"))
            .and_then(Value::as_bool);
        let status = p
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        let failed_count = p.get("failed").and_then(Value::as_i64).unwrap_or(0);
        let ledger_fail = p
            .get("tool_ledger")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|e| e.get("status").and_then(Value::as_str) == Some("FAIL"))
            });
        if is_err
            || passed == Some(false)
            || failed_count > 0
            || ledger_fail
            || matches!(status.as_deref(), Some("fail" | "failed" | "error" | "red"))
        {
            let why = p
                .get("error")
                .or_else(|| p.get("summary"))
                .and_then(Value::as_str)
                .unwrap_or("mechanical gate failed");
            set_mechanical_gate(state, session, bare, true, why);
            return;
        }
        if passed == Some(true)
            || matches!(status.as_deref(), Some("pass" | "passed" | "ok" | "green"))
        {
            set_mechanical_gate(state, session, bare, false, "passed");
            return;
        }
    }
    if is_err {
        set_mechanical_gate(state, session, bare, true, "tool returned error");
    }
}

/// Whether `role` is a critic/reviewer role subject to mechanical gate short-circuit.
pub fn is_critic_role(cfg: &Config, agent_type: &str) -> bool {
    matches!(
        cfg.templates.role_for(agent_type),
        Some("critic" | "reviewer" | "review")
    )
}

/// `PreToolUse` check for subagent dispatch / resume tools:
/// 1. Denies resuming any `agent_id` previously marked `DISPOSED`.
/// 2. Denies dispatching a `critic`/`reviewer` (`critic_invocations == 0`)
///    while `Trammel`/`Chisel` mechanical gates are red.
pub fn check_dispatch_gate(
    cfg: &Config,
    project: &Path,
    state: &Path,
    v: &Value,
) -> Option<String> {
    let tool = v.get("tool_name").and_then(Value::as_str).unwrap_or("");
    if !DISPATCH_TOOLS.contains(&tool) {
        return None;
    }
    let input = v.get("tool_input")?;
    let session = v.get("session_id").and_then(Value::as_str).unwrap_or("");

    // 1. Refuse resuming a DISPOSED subagent session ID.
    for key in ["resume", "agent_id", "agentId", "subagent_id", "subagentId"] {
        if let Some(id) = input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(why) = disposed_reason(state, session, id) {
                return Some(format!(
                    "Subagent `{id}` is {why} and must never be resumed; start a fresh Gen-2 clean-slate subagent with a FailureCapsule."
                ));
            }
        }
    }

    // 2. Short-circuit critic dispatch while mechanical gates are red.
    let role_hint = ["subagent_type", "agent_type", "agentType", "role", "name"]
        .iter()
        .find_map(|k| input.get(k).and_then(Value::as_str).map(str::trim))
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    if !role_hint.is_empty() && is_critic_role(cfg, role_hint) {
        if let Some(red_why) = mechanical_gates_red(state, session, project) {
            return Some(format!(
                "Mechanical critic short-circuit: critic dispatch blocked (critic_invocations == 0) while Trammel/Chisel mechanical gates are red ({red_why}). Fix mechanical gates before invoking a critic."
            ));
        }
    }
    None
}

// ---------- Declared write_set persistence & validation ----------

/// Extract an optional `write_set` (or `writeSet` / `scope`) array of path globs
/// from a hook JSON payload (or `agent-<id>.meta.json` beside its transcript).
pub fn extract_write_set(v: &Value) -> Option<Vec<String>> {
    let from_obj = |obj: &Value| -> Option<Vec<String>> {
        for key in ["write_set", "writeSet", "scope"] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                let items: Vec<String> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.trim().replace('\\', "/"))
                    .filter(|s| !s.is_empty())
                    .collect();
                return Some(items);
            }
        }
        None
    };
    if let Some(ws) = from_obj(v) {
        return Some(ws);
    }
    let meta = crate::context::record_of(v)?.with_extension("meta.json");
    let raw = std::fs::read_to_string(meta).ok()?;
    let mv = mh_json::parse(raw.trim()).ok()?;
    from_obj(&mv)
}

/// Persist `patterns` for `agent_id` at `SubagentStart`.
pub fn save_write_set(state: &Path, session: &str, agent_id: &str, patterns: &[String]) {
    let id = agent_id.trim();
    if id.is_empty() {
        return;
    }
    let path = writeset_file(state, session, id);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut body = String::new();
    for p in patterns {
        let p = p.trim().replace('\\', "/");
        if !p.is_empty() {
            body.push_str(&p);
            body.push('\n');
        }
    }
    let _ = std::fs::write(&path, body);
}

/// Load a persisted `write_set` for `agent_id`, if one was saved at `SubagentStart`.
pub fn load_write_set(state: &Path, session: &str, agent_id: &str) -> Option<Vec<String>> {
    let id = agent_id.trim();
    if id.is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(writeset_file(state, session, id)).ok()?;
    Some(
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// Remove persisted `write_set` once a subagent finishes cleanly.
pub fn clear_write_set(state: &Path, session: &str, agent_id: &str) {
    let id = agent_id.trim();
    if !id.is_empty() {
        let _ = std::fs::remove_file(writeset_file(state, session, id));
    }
}

/// Check `mutated` project-relative paths against:
/// 1. `cfg.brief.protected` (always forbidden fail-closed, including shell writes)
/// 2. `write_set` (when `Some`, every mutated path must match at least one pattern)
///
/// Returns `(protected_violations, out_of_scope_violations)`.
pub fn check_mutated_scope(
    cfg: &Config,
    write_set: Option<&[String]>,
    mutated: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut protected_hits = Vec::new();
    let mut scope_hits = Vec::new();
    for raw in mutated {
        let rel = raw.trim().replace('\\', "/");
        let rel = rel.trim_start_matches("./");
        if rel.is_empty() {
            continue;
        }
        if let Some(pat) = cfg
            .brief
            .protected
            .iter()
            .find(|pat| mh_core::config::path_matches(pat, rel))
        {
            protected_hits.push(format!("{rel} (matches brief.protected `{pat}`)"));
        }
        if let Some(ws) = write_set {
            // Mem-Harness itself writes handback reports into .swarmwork/handbacks/
            // during SubagentStop; never flag those harness-owned reports as out-of-scope.
            if rel.starts_with(".swarmwork/handbacks/") {
                continue;
            }
            let allowed = ws.iter().any(|pat| mh_core::config::path_matches(pat, rel));
            if !allowed {
                scope_hits.push(rel.to_string());
            }
        }
    }
    (protected_hits, scope_hits)
}

// ---------- Shared Chisel verification_contract ----------

/// Load a shared Chisel Contract 5 `verification_contract` from:
/// 1. Inline hook payload (`verification_contract` / `verificationContract`)
/// 2. `<project>/.swarmwork/verification_contract.json`
/// 3. `<harness>/verification_contract.json`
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

// ---------- Two-Phase Closure sequencing (IDEA-15, PA-03) ----------

/// Warn if a derived index sync tool (`wikifier_record_change` / `record_changes`)
/// is called while the git working tree still has uncommitted product changes
/// (Phase 1 atomic commit MUST happen before Phase 2 derived index sync).
pub fn two_phase_closure_note(
    tool_name: &str,
    project: &Path,
    timeout: Duration,
    run: &Runner,
) -> Option<String> {
    let bare = tool_name.rsplit("__").next().unwrap_or(tool_name);
    if !matches!(bare, "wikifier_record_change" | "wikifier_record_changes") {
        return None;
    }
    let out = run(
        "git",
        &["--no-optional-locks", "status", "--porcelain=v1"],
        project,
        timeout,
    )
    .ok()?;
    if out.code != Some(0) {
        return None;
    }
    let dirty_product = out.stdout.lines().any(|line| {
        let path = line.get(3..).unwrap_or("").trim().replace('\\', "/");
        !path.is_empty()
            && !path.starts_with(".wikifier/")
            && !path.starts_with(".swarmnotes/")
            && !path.starts_with(".libellus/")
            && !path.starts_with(".adsertio/")
            && !path.starts_with(".swarmwork/")
    });
    dirty_product.then(|| {
        "Mem-Harness (Two-Phase Closure): uncommitted product edits detected while running derived index sync. Complete Phase 1 (atomic git commit of product code + durable memory) strictly BEFORE Phase 2 (derived index sync).".to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_state(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mh-gates-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn disposed_sessions_cannot_be_resumed() {
        let st = tmp_state("disposed");
        let cfg = Config::builtin();
        mark_disposed(&st, "s1", "agent-bad", "timed_out=true");
        assert!(disposed_reason(&st, "s1", "agent-bad")
            .unwrap()
            .contains("DISPOSED"));
        let resume = mh_json::parse(
            r#"{"session_id":"s1","tool_name":"Agent","tool_input":{"resume":"agent-bad"}}"#,
        )
        .unwrap();
        let deny = check_dispatch_gate(&cfg, &st, &st, &resume).expect("must deny resume");
        assert!(
            deny.contains("DISPOSED") && deny.contains("never be resumed"),
            "{deny}"
        );
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn mechanical_gate_red_short_circuits_critic_dispatch() {
        let st = tmp_state("shortcircuit");
        let cfg = Config::builtin();
        set_mechanical_gate(&st, "s1", "trammel_verify_step", true, "cargo test failed");
        assert_eq!(critic_invocations(&st, "s1"), 0);
        let dispatch = mh_json::parse(
            r#"{"session_id":"s1","tool_name":"Agent","tool_input":{"subagent_type":"critic"}}"#,
        )
        .unwrap();
        let deny = check_dispatch_gate(&cfg, &st, &st, &dispatch).expect("critic must be blocked");
        assert!(deny.contains("critic_invocations == 0"), "{deny}");
        assert_eq!(critic_invocations(&st, "s1"), 0);

        // Builder dispatch is still allowed so builder can fix the red gate.
        let build = mh_json::parse(
            r#"{"session_id":"s1","tool_name":"Agent","tool_input":{"subagent_type":"builder"}}"#,
        )
        .unwrap();
        assert!(check_dispatch_gate(&cfg, &st, &st, &build).is_none());

        // Once gate passes, critic dispatch is allowed.
        set_mechanical_gate(&st, "s1", "trammel_verify_step", false, "passed");
        assert!(check_dispatch_gate(&cfg, &st, &st, &dispatch).is_none());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn write_set_and_protected_checks_flag_violations() {
        let mut cfg = Config::builtin();
        cfg.brief.protected = vec!["ci/gate/*.toml".into()];
        let ws = vec!["src/parser/*".to_string()];
        let mutated = vec![
            "src/parser/frame.rs".to_string(),
            "src/auth/jwt.rs".to_string(),
            "ci/gate/policy.toml".to_string(),
        ];
        let (prot, scope) = check_mutated_scope(&cfg, Some(&ws), &mutated);
        assert_eq!(prot.len(), 1);
        assert!(prot[0].contains("ci/gate/policy.toml"));
        assert_eq!(scope, vec!["src/auth/jwt.rs", "ci/gate/policy.toml"]);
    }
}
