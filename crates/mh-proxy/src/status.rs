//! Compact-by-default (`<2 KB`) `harness_status` with honest 5-state health
//! (`UNINDEXED | INDEXING | READY_EMPTY | READY | ERROR` + `NOT_INSTALLED`)
//! and full diagnostic mode under `verbose: true` (Bugs 3 & 4).
//!
//! Eliminates false-green `PASS` on 0-call or uninitialized stores: `PASS`/`FAIL`
//! in `tool_ledger` are reserved strictly for exercised/failed backends, while
//! unindexed, indexing, ready-empty, and 0-call backends report `NOT_RUN` with
//! their exact honest `HealthState`.

use crate::catalog::ReadOnly;
use mh_backend::Backend;
use mh_core::contract::{ToolLedgerEntry, ToolStatus};
use mh_core::velum::compact::{shape_json_object, CompactConfig};
use mh_core::{Config, HealthState, HostProfile};
use mh_hooks::ready::Readiness;
use mh_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// Default compact budget for `harness_status` (well under 2 KB).
pub const COMPACT_STATUS_BYTES: usize = 1800;

/// Snapshot of one backend slot in the proxy.
#[derive(Clone, Debug, Default)]
pub struct SlotSnapshot {
    pub settled: bool,
    pub spawned: bool,
    pub from_cache: bool,
    pub not_installed: bool,
    pub error: Option<String>,
    pub exited: Option<String>,
}

/// Inputs required to construct a compact or verbose `harness_status` reply.
pub struct StatusInput<'a> {
    pub cfg: &'a Config,
    pub host_profile: HostProfile,
    pub project: Option<&'a Path>,
    pub data_dir: Option<&'a Path>,
    pub backends: &'a [Arc<dyn Backend>],
    pub slots: &'a [SlotSnapshot],
    pub counts: &'a [usize],
    pub hidden: &'a [usize],
    pub ignored_disable: &'a [Vec<String>],
    pub read_only: &'a ReadOnly,
    pub listing: Value,
    pub jobs: Vec<(usize, String, String, String)>,
    pub usage_json: Value,
    pub calls_by_backend: &'a BTreeMap<String, u64>,
    pub seal_feed: Value,
    pub failures_json: Value,
    pub failures_total: u64,
    pub native_tools: usize,
    pub readiness: &'a [Readiness],
    pub verbose: bool,
}

#[derive(Default)]
struct HealthTally {
    ready: u64,
    ready_empty: u64,
    indexing: u64,
    unindexed: u64,
    error: u64,
    not_installed: u64,
}

impl HealthTally {
    fn to_value(&self) -> Value {
        Value::obj(vec![
            ("READY", Value::int(self.ready as i64)),
            ("READY_EMPTY", Value::int(self.ready_empty as i64)),
            ("INDEXING", Value::int(self.indexing as i64)),
            ("UNINDEXED", Value::int(self.unindexed as i64)),
            ("ERROR", Value::int(self.error as i64)),
            ("NOT_INSTALLED", Value::int(self.not_installed as i64)),
        ])
    }
}

fn classify_health(
    state: &str,
    slot: &SlotSnapshot,
    ready_item: Option<&Readiness>,
    error: Option<&str>,
) -> (&'static str, Option<HealthState>) {
    if slot.not_installed || ready_item.is_some_and(Readiness::is_not_installed) {
        return ("NOT_INSTALLED", None);
    }
    if let Some(msg) = error {
        let low = msg.to_ascii_lowercase();
        if low.contains("not found") || low.contains("cannot find") || low.contains("no such file")
        {
            return ("NOT_INSTALLED", None);
        }
        return ("ERROR", Some(HealthState::Error));
    }
    if state == "failed" {
        return ("ERROR", Some(HealthState::Error));
    }
    if let Some(r) = ready_item {
        let h = r.effective_health();
        return (h.as_str(), Some(h));
    }
    if state == "starting" {
        return ("INDEXING", Some(HealthState::Indexing));
    }
    ("UNINDEXED", Some(HealthState::Unindexed))
}

struct LedgerCtx<'a> {
    name: &'a str,
    health_str: &'a str,
    health: Option<HealthState>,
    ver: &'a str,
    tool_count: usize,
    calls: u64,
    error: Option<&'a str>,
    ready_item: Option<&'a Readiness>,
}

fn ledger_entry(c: &LedgerCtx<'_>) -> ToolLedgerEntry {
    if c.health_str == "NOT_INSTALLED" {
        let msg = c
            .error
            .or_else(|| c.ready_item.map(|r| r.summary.as_str()))
            .unwrap_or("binary not installed");
        return ToolLedgerEntry::new(c.name, ToolStatus::NotInstalled, msg);
    }
    if let Some(msg) = c.error {
        let st = if mh_core::contract::is_unsupported_env_error(msg) {
            ToolStatus::UnsupportedEnv
        } else {
            ToolStatus::Fail
        };
        return ToolLedgerEntry::new(c.name, st, msg);
    }
    let summary = c
        .ready_item
        .map(|r| r.summary.as_str())
        .unwrap_or("readiness unknown");
    let ver = c.ver;
    let tool_count = c.tool_count;
    let calls = c.calls;
    match c.health {
        Some(HealthState::Error) => {
            let st = if mh_core::contract::is_unsupported_env_error(summary) {
                ToolStatus::UnsupportedEnv
            } else {
                ToolStatus::Fail
            };
            ToolLedgerEntry::new(
                c.name,
                st,
                &format!("v{ver} ({tool_count} tools): {summary}"),
            )
        }
        Some(HealthState::Ready) => {
            if calls > 0 {
                ToolLedgerEntry::new(
                    c.name,
                    ToolStatus::Pass,
                    &format!("READY ({calls} calls, v{ver}, {tool_count} tools): {summary}"),
                )
            } else {
                ToolLedgerEntry::new(
                    c.name,
                    ToolStatus::NotRun,
                    &format!("READY (0 calls this session, v{ver}, {tool_count} tools): {summary}"),
                )
            }
        }
        Some(HealthState::ReadyEmpty) => ToolLedgerEntry::new(
            c.name,
            ToolStatus::NotRun,
            &format!("READY_EMPTY (v{ver}, {tool_count} tools): {summary}"),
        ),
        Some(HealthState::Indexing) => ToolLedgerEntry::new(
            c.name,
            ToolStatus::NotRun,
            &format!("INDEXING (v{ver}, {tool_count} tools): {summary}"),
        ),
        Some(HealthState::Unindexed) | None => ToolLedgerEntry::new(
            c.name,
            ToolStatus::NotRun,
            &format!("UNINDEXED (v{ver}, {tool_count} tools): {summary}"),
        ),
    }
}

/// Build either the `<2 KB` compact summary (`verbose == false`) or the full
/// diagnostic object (`verbose == true`).
pub fn build_status(inp: StatusInput<'_>) -> Value {
    let names: Vec<&str> = inp.backends.iter().map(|b| b.name()).collect();
    let mut backends = Vec::new();
    let mut ledger: Vec<ToolLedgerEntry> = Vec::new();
    let mut tally = HealthTally::default();
    let mut non_ready: Vec<Value> = Vec::new();
    let mut spawned_count = 0usize;
    let mut cached_count = 0usize;

    for (i, b) in inp.backends.iter().enumerate() {
        let status = b.status();
        let slot = inp.slots.get(i).cloned().unwrap_or_default();
        if status.up || slot.spawned {
            spawned_count += 1;
        }
        if slot.from_cache {
            cached_count += 1;
        }
        let state = if slot.not_installed {
            "not_installed"
        } else if !slot.settled {
            "starting"
        } else if slot.error.is_some() {
            "failed"
        } else if status.up {
            "up"
        } else if slot.from_cache {
            "lazy"
        } else {
            "down"
        };
        let error = slot.error.clone().or(status.error.clone());
        let ready_item = inp.readiness.iter().find(|r| r.backend == b.name());
        let (health_str, health_opt) = classify_health(state, &slot, ready_item, error.as_deref());
        match health_str {
            "READY" => tally.ready += 1,
            "READY_EMPTY" => tally.ready_empty += 1,
            "INDEXING" => tally.indexing += 1,
            "UNINDEXED" => tally.unindexed += 1,
            "ERROR" => tally.error += 1,
            _ => tally.not_installed += 1,
        }
        if matches!(health_str, "UNINDEXED" | "INDEXING" | "ERROR") {
            let fix = ready_item
                .and_then(|r| r.fix.clone())
                .or_else(|| error.clone())
                .unwrap_or_else(|| format!("check {} readiness", b.name()));
            non_ready.push(Value::obj(vec![
                ("backend", Value::str(b.name())),
                ("health", Value::str(health_str)),
                ("fix", Value::str(mh_core::text::summary(&fix, 96))),
            ]));
        }

        let ver = status
            .server_info
            .as_ref()
            .and_then(|info| info.get("version"))
            .and_then(Value::as_str)
            .or_else(|| ready_item.and_then(|r| r.version.as_deref()))
            .unwrap_or("");
        let tool_count = inp.counts.get(i).copied().unwrap_or(0);
        let calls = inp.calls_by_backend.get(b.name()).copied().unwrap_or(0);
        ledger.push(ledger_entry(&LedgerCtx {
            name: b.name(),
            health_str,
            health: health_opt,
            ver,
            tool_count,
            calls,
            error: error.as_deref(),
            ready_item,
        }));

        if inp.verbose {
            let opt = |s: Option<String>| s.map(Value::str).unwrap_or(Value::Null);
            let server = match &status.server_info {
                Some(info) => Value::obj(vec![
                    ("name", info.get("name").cloned().unwrap_or(Value::Null)),
                    (
                        "version",
                        info.get("version").cloned().unwrap_or(Value::Null),
                    ),
                ]),
                None => Value::Null,
            };
            let disabled = inp
                .cfg
                .disabled_in(b.name())
                .into_iter()
                .map(Value::str)
                .collect();
            let ready = ready_item.map(Readiness::to_value).unwrap_or_else(|| {
                Value::obj(vec![
                    ("ready", Value::Null),
                    ("state", Value::str("unknown")),
                    ("health", Value::str(health_str)),
                    (
                        "summary",
                        Value::str("unknown: the harness has no project folder to ask in"),
                    ),
                    ("fix", Value::Null),
                ])
            });
            backends.push(Value::obj(vec![
                ("name", Value::str(b.name())),
                ("health", Value::str(health_str)),
                ("ready", ready),
                ("state", Value::str(state)),
                ("up", Value::Bool(status.up)),
                ("spawned", Value::Bool(status.up || slot.spawned)),
                ("from_cache", Value::Bool(slot.from_cache)),
                ("starts", Value::int(i64::from(status.starts))),
                ("error", opt(error)),
                ("exited", opt(slot.exited.clone())),
                ("server", server),
                ("tools", Value::int(tool_count as i64)),
                ("disabled", Value::Array(disabled)),
                (
                    "hidden",
                    Value::int(inp.hidden.get(i).copied().unwrap_or(0) as i64),
                ),
                (
                    "ignored_disable",
                    Value::Array(
                        inp.ignored_disable
                            .get(i)
                            .into_iter()
                            .flatten()
                            .cloned()
                            .map(Value::str)
                            .collect(),
                    ),
                ),
            ]));
        }
    }

    let gate = inp.project.map(|proj| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let ctx = mh_hooks::verdict::Ctx {
            project: proj,
            harness: inp.data_dir,
            run: &mh_hooks::run_command,
            now,
        };
        mh_hooks::verdict::status_value(&ctx)
    });
    let spec_lock = inp
        .project
        .map(mh_hooks::protect::spec_lock_summary)
        .unwrap_or_default();
    let mut spec_lock_val = Value::obj(vec![
        ("configured", Value::Bool(spec_lock.configured)),
        ("locked_count", Value::int(spec_lock.locked_count as i64)),
        ("damaged", Value::Bool(spec_lock.damaged)),
    ]);
    if spec_lock.damaged || spec_lock.error.is_some() {
        let err = spec_lock
            .error
            .as_deref()
            .unwrap_or("corrupt `.sigillum/spec-lock.manifest`");
        spec_lock_val.set("error", Value::str(err));
        tally.error += 1;
        non_ready.push(Value::obj(vec![
            ("backend", Value::str("spec_lock")),
            ("health", Value::str("ERROR")),
            ("fix", Value::str(mh_core::text::summary(err, 96))),
        ]));
        ledger.push(ToolLedgerEntry::new(
            "spec_lock",
            ToolStatus::Fail,
            &format!("Spec-Lock ERROR (damaged): {err}"),
        ));
    }

    if !inp.verbose {
        let listed_n = inp
            .listing
            .get("listed")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let on_n = inp.listing.get("on").and_then(Value::as_i64).unwrap_or(0);
        let gate_compact = match &gate {
            Some(g) => {
                let red = g.get("red").and_then(Value::as_array).map_or(0, Vec::len);
                let waived = g
                    .get("waivers")
                    .or_else(|| g.get("waived"))
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                Value::obj(vec![
                    ("red_count", Value::int(red as i64)),
                    ("waived_count", Value::int(waived as i64)),
                ])
            }
            None => Value::Null,
        };
        let mut compact = Value::obj(vec![
            (
                "project_root",
                inp.project
                    .map(|p| Value::str(p.to_string_lossy()))
                    .unwrap_or(Value::Null),
            ),
            ("host_profile", Value::str(inp.host_profile.kind.as_str())),
            ("health_counts", tally.to_value()),
            ("non_ready", Value::Array(non_ready)),
            (
                "tools",
                Value::obj(vec![
                    ("listed", Value::int(listed_n)),
                    ("on", Value::int(on_n)),
                    ("spawned_backends", Value::int(spawned_count as i64)),
                    ("cached_backends", Value::int(cached_count as i64)),
                ]),
            ),
            ("gate", gate_compact),
            ("active_jobs", Value::int(inp.jobs.len() as i64)),
            ("failures_count", Value::int(inp.failures_total as i64)),
            ("spec_lock", spec_lock_val),
        ]);
        if let Some(tier) = mh_core::HostKind::wrapped_sandbox_tier() {
            compact.set("wrapped_sandbox", Value::str(tier));
        }
        let mut compact = mh_core::redact::sanitize_json_strings(compact);
        let hint = "Pass verbose: true for full backend diagnostics, allow_list, ownership, failures, and tool_ledger.";
        if let Ok(jv) = mh_core::velum::json::JsonValue::parse(&compact.to_json()) {
            let shaped = shape_json_object(
                jv,
                &CompactConfig::compact(COMPACT_STATUS_BYTES).with_hint(hint),
            );
            if shaped.truncated_count > 0 {
                if let Ok(parsed) = mh_json::parse(&shaped.value.to_json_string()) {
                    return parsed;
                }
            }
        }
        compact.set("verbose_hint", Value::str(hint));
        return compact;
    }

    let ownership = inp
        .cfg
        .ownership
        .iter()
        .map(|o| {
            let why = if o.feature == "sub-agent-registry" {
                inp.host_profile.sub_agent_ownership_why().to_string()
            } else {
                o.why.clone()
            };
            Value::obj(vec![
                ("feature", Value::str(o.feature.clone())),
                ("owner", Value::str(o.owner.clone())),
                ("why", Value::str(why)),
            ])
        })
        .collect();
    let jobs: Vec<Value> = inp
        .jobs
        .into_iter()
        .map(|(i, id, tool, started)| {
            Value::obj(vec![
                ("backend", Value::str(names.get(i).copied().unwrap_or("?"))),
                ("job_id", Value::str(id)),
                ("tool", Value::str(tool)),
                ("started_at", Value::str(started)),
            ])
        })
        .collect();
    let mut out = Value::obj(vec![
        ("config", Value::str(inp.cfg.source.clone())),
        (
            "project_root",
            inp.project
                .map(|p| Value::str(p.to_string_lossy()))
                .unwrap_or(Value::Null),
        ),
        ("host_profile", Value::str(inp.host_profile.kind.as_str())),
        ("health_counts", tally.to_value()),
        ("spec_lock", spec_lock_val),
        ("tools", inp.listing),
        ("backends", Value::Array(backends)),
        ("read_only_tools", inp.read_only.to_value()),
        (
            "allow_list",
            Value::str(inp.read_only.allow_line_for(&inp.host_profile)),
        ),
        (
            "reviewer_allow_list",
            Value::str(inp.read_only.reviewer_line_for(&inp.host_profile)),
        ),
        ("seeded_fault_tools", inp.read_only.seeded_value()),
        (
            "jobs",
            Value::obj(vec![
                ("waiting_on", Value::Array(jobs)),
                (
                    "note",
                    Value::str(
                        "the harness waits on jobs answered early and tells the next hook when each ends",
                    ),
                ),
            ]),
        ),
        ("calls_this_session", inp.usage_json),
        ("seal_feed", inp.seal_feed),
        ("failures", inp.failures_json),
        ("ownership", Value::Array(ownership)),
        ("tool_ledger", mh_core::contract::ledger_to_value(&ledger)),
        (
            "coordinator_non_ic",
            Value::Bool(inp.cfg.brief.coordinator_non_ic),
        ),
        ("native_tools", Value::int(inp.native_tools as i64)),
    ]);
    if let Some(g) = gate {
        out.set("gate", g);
    }
    if let Some(line) = inp.read_only.not_listed_line() {
        out.set("read_only_not_listed", Value::str(line));
    }
    if let Some(tier) = mh_core::HostKind::wrapped_sandbox_tier() {
        out.set("wrapped_sandbox", Value::str(tier));
    }
    mh_core::redact::sanitize_json_strings(out)
}
