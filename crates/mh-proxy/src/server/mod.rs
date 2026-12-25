//! The MCP server loop: reads requests on the calling thread, answers slow
//! work (tool calls, the first `tools/list`) on threads of their own, and
//! keeps the merged catalog current as backends come and go.
//!
//! Locks: `state` may be held while taking `out` (a reply or notification
//! written under `state` cannot be overtaken by a catalog change); `inflight`
//! and `active` are leaves, never held while taking another lock. No lock is
//! held while calling into a backend: a backend may hold its own lock while
//! it reports an event, which takes `state`. `state_cv` (paired with
//! `state`) is notified on every fetch result, on every cancel, and on
//! shutdown, each time with `state` held so a waiter cannot miss it.

use crate::catalog::{Catalog, Target};
mod dispatch;
mod fetch;
mod helpers;
mod jobs_watch;
mod lifecycle;
mod protocol;
mod run;
mod seals_feed;
mod tools;

use helpers::{
    backoff, first_text, panic_text, read_line_capped, reply_error, reply_failed, result_failed,
    wants_array, wants_string, Line,
};
pub use run::run;

use crate::{assist, facade, jobs, router, schema_cache, seals, status, text};
use crate::{NativeTool, Options};
use mh_backend::{Backend, BackendEvent, CallError, CancelToken, EventSink};
use mh_core::faults::{self, Failure, Faults};
use mh_core::{inbox, usage, Config, HostKind, HostProfile};
use mh_json::Value;
use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Protocol versions this server speaks, newest first. Not 2025-03-26:
/// it requires JSON-RPC batches, which this server does not take.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];
/// Answered when the client asks for a version not in the list: the newest.
pub const DEFAULT_PROTOCOL: &str = PROTOCOL_VERSIONS[0];
/// The longest input line read (`4 MiB`, matching all 19 suite backends);
/// a longer one retains an 8 KiB prefix, is answered `-32600` preserving any
/// top-level primitive `"id"`, and is skipped (`MR2-L-10`).
pub const MAX_LINE: usize = 4 << 20;
/// Outbound backend JSON-RPC request cap (`<= 4 MiB` default, `<= 1 MiB` for `hub`, `C2-CB-1`).
pub const MAX_BACKEND_LINE_DEFAULT: usize = 4 << 20;
pub const MAX_BACKEND_LINE_HUB: usize = 1 << 20;

pub(super) fn backend_max_outbound_line(backend_name: &str) -> usize {
    if backend_name.eq_ignore_ascii_case("hub") {
        MAX_BACKEND_LINE_HUB
    } else {
        MAX_BACKEND_LINE_DEFAULT
    }
}
/// The first `tools/list` waits at most this long (from startup) for backends.
const LIST_WAIT: Duration = Duration::from_secs(20);
/// On input EOF, how long to wait in all for calls and fetches still running.
const DRAIN_WAIT: Duration = Duration::from_secs(3);
/// After a failed fetch, the next retry waits this long, doubling per
/// failure up to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// The timer retries a failed backend this many times in a row; after that
/// only a `tools/list` (at most every [`RETRY_MAX`]) or a call to one of
/// its tools starts it again.
const AUTO_RETRIES: u32 = 8;
/// A call under a backend that is starting waits at most this long for it.
const CALL_FETCH_WAIT: Duration = Duration::from_secs(60);

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

/// MCP (RFC 5424) log levels, least severe first.
const LOG_LEVELS: [&str; 8] = [
    "debug",
    "info",
    "notice",
    "warning",
    "error",
    "critical",
    "alert",
    "emergency",
];

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn log(msg: &str) {
    eprintln!("mem-harness: {msg}");
}

/// What the proxy knows about one backend's tools.
#[derive(Clone, Default)]
struct Slot {
    /// Bumped by every fetch; a fetch whose number is stale is discarded.
    generation: u64,
    /// The startup fetch (or a later one, or cache load) has finished, ok or not.
    settled: bool,
    /// Whether this backend's child process has been spawned (for lazy-spawn tracking).
    spawned: bool,
    /// Whether `tools` were loaded from the disk schema cache without spawning.
    from_cache: bool,
    /// Installed backend whose disk schema cache missed at lazy-spawn startup
    /// and still needs one non-blocking background schema discovery probe.
    cold_probe: bool,
    /// Set when an actual tool call wants this backend kept alive instead of
    /// being reaped right after a cold schema discovery probe.
    keep_alive: bool,
    /// Whether the backend binary was absent from PATH / ~/.mem-harness/bin / ~/.cargo/bin.
    not_installed: bool,
    /// Resolved binary path and cache key hash (for writing back fresh schemas).
    cache_binary: Option<PathBuf>,
    cache_key: Option<String>,
    /// Last time this backend was actively used (for idle-reap).
    last_used: Option<Instant>,
    tools: Vec<Value>,
    /// Why the last start or `tools/list` failed.
    error: Option<String>,
    /// Why the process last ended, from `BackendEvent::Exited`.
    exited: Option<String>,
    /// A fetch is running (set and cleared under the state lock).
    fetching: bool,
    /// Number of active calls currently holding a lease on this primary backend.
    in_use: usize,
    /// Set by `idle_reap_loop` while shutting down this primary backend outside
    /// the state lock; new calls wait on `state_cv` until `reaping == false`.
    reaping: bool,
    /// Fetches that failed in a row.
    failures: u32,
    /// When a failed backend may be fetched again by the timer or a list.
    retry_at: Option<Instant>,
    /// A `ToolsChanged` arrived while a fetch ran: list again after it.
    dirty: bool,
}

impl Slot {
    fn failed(&self) -> bool {
        self.settled && self.error.is_some()
    }
}

#[derive(Default)]
struct State {
    slots: Vec<Slot>,
    catalog: Catalog,
    initialized: bool,
    /// The client has been sent a `tools/list` reply.
    listed: bool,
    /// Background cold-cache schema discovery has already been launched.
    cold_discovery_started: bool,
    logged: HashSet<String>,
}

/// Calls this session, per backend (`harness` for native tools): calls,
/// errors, and calls per exposed tool.
struct Counts {
    id: String,
    started_at: String,
    by: BTreeMap<String, (u64, u64, BTreeMap<String, u64>)>,
    /// Backend order for the saved file: `harness` last.
    order: Vec<String>,
    last_save: Instant,
}

impl Counts {
    fn session(&self, ended: bool) -> usage::Session {
        usage::Session {
            id: self.id.clone(),
            started_at: self.started_at.clone(),
            updated_at: inbox::utc_now(),
            ended,
            backends: self
                .order
                .iter()
                .map(|n| {
                    let (calls, errors, tools) = self.by.get(n).cloned().unwrap_or_default();
                    usage::BackendUse {
                        name: n.clone(),
                        calls,
                        errors,
                        tools: tools.into_iter().collect(),
                    }
                })
                .collect(),
        }
    }
}

/// Host-aware built-in tools: always registers `harness_call` (`Target::Call`)
/// whenever `listed_tools` is configured OR under `--host agy` (`C1-E2E-2`),
/// because `--host agy` mutes overlapping tools even without `MEM_HARNESS_SHORTLIST=1`.
pub fn builtin_defs_for_host(cfg: &Config, host_profile: &HostProfile) -> Vec<(Value, Target)> {
    let kinds: Vec<&str> = cfg.templates.texts.keys().map(String::as_str).collect();
    let mut v = vec![
        (text::status_def(), Target::Status),
        (text::ask_def(), Target::Ask),
        (text::lint_def(), Target::LintBrief),
    ];
    v.extend(facade::builtin_defs());
    if !kinds.is_empty() {
        v.push((text::template_def(&kinds), Target::Template));
    }
    if cfg.listed_tools.is_some() || host_profile.kind == HostKind::Agy {
        v.push((text::call_def(), Target::Call));
    }
    v
}

pub struct Shared {
    cfg: Config,
    instructions: String,
    natives: Vec<NativeTool>,
    native_defs: Vec<(Value, Target)>,
    project: Option<PathBuf>,
    /// The harness's folder for the project: inbox and usage files.
    data_dir: Option<PathBuf>,
    jobs: jobs::Table,
    /// Routed per-job harness data directories so multi-repo jobs write inbox
    /// records into the routed repo's `_harness/` rather than the startup repo's (`MH2-4`).
    job_data_dirs: Mutex<HashMap<(usize, String), PathBuf>>,
    /// Orders a record's write against the agent collecting the job (leaf lock).
    inbox_lock: Mutex<()>,
    counts: Mutex<Counts>,
    job_wait_s: u64,
    job_poll: Duration,
    job_max: Duration,
    usage_every: Duration,
    backends: OnceLock<Vec<Arc<dyn Backend>>>,
    out: Mutex<Box<dyn Write + Send>>,
    state: Mutex<State>,
    state_cv: Condvar,
    inflight: Mutex<HashMap<String, CancelToken>>,
    active: Mutex<usize>,
    active_cv: Condvar,
    /// In-flight calls awaiting lazy/cold `fetch_for_call` discovery or composite
    /// facade fan-out so piped stdin EOF drains them before shutting down (`C1-CB-10`).
    pending_fetches: Mutex<usize>,
    pending_fetches_cv: Condvar,
    started: Instant,
    eof: AtomicBool,
    closing: AtomicBool,
    /// Index into [`LOG_LEVELS`]: relayed `notifications/message` below it
    /// are dropped (`logging/setLevel`).
    log_min: AtomicUsize,
    retry_timer: bool,
    lazy_spawn: bool,
    idle_reap_s: u64,
    host_profile: HostProfile,
    schema_cache_dir: Option<PathBuf>,
    allow_home_root: bool,
    require_project_root: bool,
    dynamic_pool: router::DynamicPool,
    event_sink: OnceLock<EventSink>,
    /// The registry feed's tally (leaf lock).
    seal_stats: Mutex<seals::Stats>,
    /// Standing faults kept in the harness folder (`faults.json`): the
    /// last failed calls per backend, the seal feed's trouble, short-list
    /// entries that match nothing. Read back at start, so a restarted
    /// server keeps them (leaf lock).
    faults: Mutex<Faults>,
    /// The seal feed's turns. Feeds reach the hub in the order of the
    /// writes they follow, so a note's open seal never lands after its
    /// resolve's closed one (they run on threads of their own).
    feed_turn: Arc<(Mutex<FeedQueue>, Condvar)>,
}

/// Tickets of the seal feed: the next to give, the one whose turn it is,
/// and later ones already ended (a thread that could not start).
#[derive(Default)]
struct FeedQueue {
    next: u64,
    turn: u64,
    ended: std::collections::BTreeSet<u64>,
}

/// One feed's ticket: ends its turn however its thread ends (or when the
/// thread never starts), so the next one runs.
struct FeedTurn(Arc<(Mutex<FeedQueue>, Condvar)>, u64);

impl FeedTurn {
    fn wait(&self) {
        let mut q = lock(&self.0 .0);
        while q.turn != self.1 {
            q = self.0 .1.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for FeedTurn {
    fn drop(&mut self) {
        let mut guard = lock(&self.0 .0);
        let q = &mut *guard;
        q.ended.insert(self.1);
        while q.ended.remove(&q.turn) {
            q.turn += 1;
        }
        self.0 .1.notify_all();
    }
}

/// Active-call RAII lease on primary backend `idx`. Prevents `idle_reap_loop`
/// from shutting down the backend mid-call and refreshes `last_used` on drop.
struct PrimaryLease {
    shared: Arc<Shared>,
    idx: usize,
}

impl Drop for PrimaryLease {
    fn drop(&mut self) {
        let mut st = lock(&self.shared.state);
        let slot = &mut st.slots[self.idx];
        slot.in_use = slot.in_use.saturating_sub(1);
        slot.last_used = Some(Instant::now());
    }
}

/// Decrements the active-thread count when a tracked thread ends.
struct ActiveGuard(Arc<Shared>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut n = lock(&self.0.active);
        *n = n.saturating_sub(1);
        self.0.active_cv.notify_all();
    }
}

/// Tracks an in-flight call that requires `fetch_for_call` (or composite facade
/// fan-out) so stdin EOF waits for it before setting `closing = true` (`C1-CB-10`).
struct PendingFetchGuard(Arc<Shared>);

impl PendingFetchGuard {
    fn enter(shared: &Arc<Shared>) -> Self {
        *lock(&shared.pending_fetches) += 1;
        Self(shared.clone())
    }
}

impl Drop for PendingFetchGuard {
    fn drop(&mut self) {
        let mut n = lock(&self.0.pending_fetches);
        *n = n.saturating_sub(1);
        self.0.pending_fetches_cv.notify_all();
    }
}

enum Reply {
    Result(Value),
    Error(i64, String, Option<Value>),
    None,
}

/// What a call to a name not yet in the catalog ends with.
enum Found {
    Target(Target),
    Unknown,
    Cancelled,
}
