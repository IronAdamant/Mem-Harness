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
use crate::{assist, jobs, seals, text};
use crate::{NativeTool, Options};
use mh_backend::{Backend, BackendEvent, CallError, CancelToken, EventSink};
use mh_core::faults::{self, Failure, Faults};
use mh_core::{inbox, usage, Config};
use mh_json::Value;
use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Protocol versions this server speaks, newest first. Not 2025-03-26:
/// it requires JSON-RPC batches, which this server does not take.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];
/// Answered when the client asks for a version not in the list: the newest.
pub const DEFAULT_PROTOCOL: &str = PROTOCOL_VERSIONS[0];
/// The longest input line read; a longer one is answered -32700 and skipped.
pub const MAX_LINE: usize = 64 << 20;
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
    /// The startup fetch (or a later one) has finished, ok or not.
    settled: bool,
    tools: Vec<Value>,
    /// Why the last start or `tools/list` failed.
    error: Option<String>,
    /// Why the process last ended, from `BackendEvent::Exited`.
    exited: Option<String>,
    /// A fetch is running (set and cleared under the state lock).
    fetching: bool,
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

/// The built-in tools, with where each leads: `harness_status` first.
pub fn builtin_defs(cfg: &Config) -> Vec<(Value, Target)> {
    let kinds: Vec<&str> = cfg.templates.texts.keys().map(String::as_str).collect();
    let mut v = vec![
        (text::status_def(), Target::Status),
        (text::ask_def(), Target::Ask),
        (text::lint_def(), Target::LintBrief),
    ];
    if !kinds.is_empty() {
        v.push((text::template_def(&kinds), Target::Template));
    }
    if cfg.listed_tools.is_some() {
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
    started: Instant,
    closing: AtomicBool,
    /// Index into [`LOG_LEVELS`]: relayed `notifications/message` below it
    /// are dropped (`logging/setLevel`).
    log_min: AtomicUsize,
    retry_timer: bool,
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

/// Decrements the active-thread count when a tracked thread ends.
struct ActiveGuard(Arc<Shared>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        let mut n = lock(&self.0.active);
        *n = n.saturating_sub(1);
        self.0.active_cv.notify_all();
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

pub fn run<R: BufRead, W: Write + Send + 'static>(
    cfg: Config,
    natives: Vec<NativeTool>,
    make_backends: impl FnOnce(EventSink) -> Vec<Arc<dyn Backend>>,
    mut input: R,
    output: W,
    opts: Options,
) -> Result<(), String> {
    let mut native_defs = builtin_defs(&cfg);
    native_defs.extend(
        natives
            .iter()
            .enumerate()
            .map(|(i, n)| (n.def.clone(), Target::Native(i))),
    );
    let mut order: Vec<String> = cfg.backends.iter().map(|b| b.name.clone()).collect();
    order.push("harness".into());
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let counts = Counts {
        id: format!("{now_ms}-{}", std::process::id()),
        started_at: inbox::utc_now(),
        by: order
            .iter()
            .map(|n| (n.clone(), (0, 0, BTreeMap::new())))
            .collect(),
        order,
        last_save: Instant::now(),
    };
    let shared = Arc::new(Shared {
        instructions: text::instructions(&cfg),
        cfg,
        natives,
        native_defs,
        project: opts.project.clone(),
        data_dir: opts.data_dir.clone(),
        jobs: jobs::Table::default(),
        inbox_lock: Mutex::new(()),
        counts: Mutex::new(counts),
        job_wait_s: opts.job_wait_s,
        job_poll: opts.job_poll,
        job_max: opts.job_max,
        usage_every: opts.usage_every,
        backends: OnceLock::new(),
        out: Mutex::new(Box::new(output)),
        state: Mutex::new(State::default()),
        state_cv: Condvar::new(),
        inflight: Mutex::new(HashMap::new()),
        active: Mutex::new(0),
        active_cv: Condvar::new(),
        started: Instant::now(),
        closing: AtomicBool::new(false),
        log_min: AtomicUsize::new(0),
        retry_timer: opts.retry_timer,
        seal_stats: Mutex::new(seals::Stats::default()),
        faults: Mutex::new(
            opts.data_dir
                .as_deref()
                .and_then(faults::load)
                .unwrap_or_default(),
        ),
        feed_turn: Arc::new((Mutex::new(FeedQueue::default()), Condvar::new())),
    });

    let weak = Arc::downgrade(&shared);
    let sink: EventSink = Arc::new(move |name: &str, ev: BackendEvent| {
        if let Some(s) = weak.upgrade() {
            s.on_event(name, ev);
        }
    });
    let backends = make_backends(sink);
    let n = backends.len();
    let _ = shared.backends.set(backends);
    shared.save_usage(false);
    {
        let mut st = lock(&shared.state);
        st.slots = vec![Slot::default(); n];
        shared.rebuild(&mut st);
    }
    for i in 0..n {
        let mut st = lock(&shared.state);
        shared.spawn_fetch(&mut st, i, true, "start");
    }
    let retry = if n > 0 && shared.retry_timer {
        let s = shared.clone();
        thread::Builder::new()
            .name("mh-retry".into())
            .spawn(move || s.retry_loop())
            .map_err(|e| log(&format!("cannot start the retry timer: {e}")))
            .ok()
    } else {
        None
    };

    let mut result = Ok(());
    let mut buf = Vec::new();
    loop {
        match read_line_capped(&mut input, &mut buf, MAX_LINE) {
            Ok(Line::Eof) => break,
            Ok(Line::Read) => {}
            Ok(Line::TooLong) => {
                // The id is found in the line's start, when it is there.
                let id = mh_json::find_id(&String::from_utf8_lossy(&buf)).unwrap_or(Value::Null);
                shared.send_error(
                    id,
                    PARSE_ERROR,
                    format!("parse error: message longer than {MAX_LINE} bytes; skipped"),
                    None,
                );
                continue;
            }
            Err(e) => {
                result = Err(format!("reading the client's input: {e}"));
                break;
            }
        }
        match std::str::from_utf8(&buf) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => shared.handle_line(line.trim()),
            Err(_) => shared.send_error(
                Value::Null,
                PARSE_ERROR,
                "parse error: invalid UTF-8".into(),
                None,
            ),
        }
    }

    // One deadline for both drains below.
    let deadline = Instant::now() + DRAIN_WAIT;
    {
        // Under the state lock, so no waiter can miss the wakeup.
        let _st = lock(&shared.state);
        shared.closing.store(true, Ordering::SeqCst);
        shared.state_cv.notify_all();
    }
    // Job watchers stop waiting; their jobs are recorded as lost below.
    for (_, _, token) in shared.jobs.open() {
        token.cancel();
    }
    if let Some(h) = retry {
        let _ = h.join();
    }
    let stoppers: Vec<_> = shared
        .backends()
        .iter()
        .cloned()
        .filter_map(|b| thread::Builder::new().spawn(move || b.shutdown()).ok())
        .collect();
    for h in stoppers {
        let _ = h.join();
    }
    let mut active = lock(&shared.active);
    while *active > 0 {
        let now = Instant::now();
        if now >= deadline {
            log(&format!("{} call(s) still running at exit", *active));
            break;
        }
        active = shared
            .active_cv
            .wait_timeout(active, deadline - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    drop(active);
    // A fetch that passed its `closing` check just before shutdown began can
    // still start its backend after the stop above. Wait for running
    // fetches (until the same deadline), then stop every backend again;
    // stopping one that is not running does nothing.
    {
        let mut st = lock(&shared.state);
        while st.slots.iter().any(|s| s.fetching) {
            let now = Instant::now();
            if now >= deadline {
                log("a backend was still starting at exit");
                break;
            }
            st = shared
                .state_cv
                .wait_timeout(st, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
    for b in shared.backends().iter() {
        b.shutdown();
    }
    for (i, id, _) in shared.jobs.open() {
        shared.finish_job(
            i,
            &id,
            "lost",
            "the session ended before the job did; its server was stopped with it. Run it again if you still need it."
                .into(),
        );
    }
    shared.save_usage(true);
    result
}

enum Line {
    Eof,
    /// `buf` holds the line (with its newline, if any).
    Read,
    /// The line was longer than the cap; it was consumed, not kept.
    TooLong,
}

/// The length of a line without its `\n` or `\r\n` terminator.
fn content_len(line: &[u8]) -> usize {
    match line {
        [.., b'\r', b'\n'] => line.len() - 2,
        [.., b'\n'] => line.len() - 1,
        _ => line.len(),
    }
}

/// Read one line into `buf`, keeping it when its content (not counting the
/// `\n` or `\r\n` that ends it) is at most `cap` bytes: a longer line is
/// read to its end and dropped, without buffering it.
/// How much of an over-long line is kept (in `buf`) after
/// [`read_line_capped`] returns `TooLong`: enough to find its id.
const TOO_LONG_PREFIX: usize = 64 * 1024;

fn read_line_capped<R: BufRead>(r: &mut R, buf: &mut Vec<u8>, cap: usize) -> io::Result<Line> {
    buf.clear();
    // Room for the content plus a two-byte terminator.
    let keep = cap.saturating_add(2);
    let mut over = false;
    let finish = |over: bool, buf: &mut Vec<u8>| {
        if over || content_len(buf) > cap {
            buf.truncate(TOO_LONG_PREFIX);
            Line::TooLong
        } else {
            Line::Read
        }
    };
    loop {
        let (used, done) = {
            let avail = match r.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if avail.is_empty() {
                if !over && buf.is_empty() {
                    return Ok(Line::Eof);
                }
                return Ok(finish(over, buf));
            }
            let (chunk, done) = match avail.iter().position(|b| *b == b'\n') {
                Some(p) => (&avail[..=p], true),
                None => (avail, false),
            };
            if !over {
                if buf.len() + chunk.len() > keep {
                    // Keep the start, where the id usually is, so the
                    // error can answer the right request.
                    over = true;
                    let room = TOO_LONG_PREFIX.saturating_sub(buf.len());
                    buf.extend_from_slice(&chunk[..room.min(chunk.len())]);
                    buf.truncate(TOO_LONG_PREFIX);
                    buf.shrink_to_fit();
                } else {
                    buf.extend_from_slice(chunk);
                }
            }
            (chunk.len(), done)
        };
        r.consume(used);
        if done {
            return Ok(finish(over, buf));
        }
    }
}

/// A tool result marked `isError`.
/// The error a failed reply gives: a result's text, or the JSON-RPC message.
fn reply_error(r: &Reply) -> String {
    match r {
        Reply::Result(v) => first_text(v),
        Reply::Error(_, m, _) => m.clone(),
        Reply::None => String::new(),
    }
}

/// Does a property's schema take an array (`type` "array" or a list
/// holding it)?
fn wants_array(schema: &Value) -> bool {
    type_has(schema, "array")
}

/// Does a property's schema also take a string? Then a string is left as is.
fn wants_string(schema: &Value) -> bool {
    type_has(schema, "string")
}

fn type_has(schema: &Value, want: &str) -> bool {
    match schema.get("type") {
        Some(Value::Str(t)) if t == want => return true,
        Some(Value::Array(ts)) if ts.iter().any(|t| t.as_str() == Some(want)) => return true,
        _ => {}
    }
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(items)) = schema.get(key) {
            if items.iter().any(|sub| type_has(sub, want)) {
                return true;
            }
        }
    }
    false
}

fn result_failed(v: &Value) -> bool {
    v.get("isError").and_then(Value::as_bool) == Some(true)
}

/// A reply that tells of a failure (an `isError` result or a JSON-RPC error).
fn reply_failed(r: &Reply) -> bool {
    match r {
        Reply::Result(v) => result_failed(v),
        Reply::Error(..) => true,
        Reply::None => false,
    }
}

/// The first text item of a tool result.
fn first_text(v: &Value) -> String {
    v.get("content")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find_map(|c| c.get("text").and_then(Value::as_str))
        })
        .unwrap_or("")
        .to_string()
}

fn panic_text(p: &(dyn Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into())
}

/// How long to wait before retrying after `failures` failed fetches in a row.
fn backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(16);
    (RETRY_FIRST * (1u32 << shift)).min(RETRY_MAX)
}

impl Shared {
    fn backends(&self) -> &[Arc<dyn Backend>] {
        self.backends.get().map(Vec::as_slice).unwrap_or(&[])
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.backends().iter().position(|b| b.name() == name)
    }

    // ---- output ----

    fn write(&self, msg: &Value) {
        let mut line = msg.to_json();
        line.push('\n');
        let mut out = lock(&self.out);
        if let Err(e) = out.write_all(line.as_bytes()).and_then(|_| out.flush()) {
            if !self.closing.load(Ordering::SeqCst) {
                log(&format!("writing to the client failed: {e}"));
            }
        }
    }

    fn send_result(&self, id: Value, result: Value) {
        self.write(&Value::obj(vec![
            ("jsonrpc", Value::str("2.0")),
            ("id", id),
            ("result", result),
        ]));
    }

    fn send_error(&self, id: Value, code: i64, message: String, data: Option<Value>) {
        let mut err = Value::obj(vec![
            ("code", Value::int(code)),
            ("message", Value::str(message)),
        ]);
        if let Some(d) = data {
            err.set("data", d);
        }
        self.write(&Value::obj(vec![
            ("jsonrpc", Value::str("2.0")),
            ("id", id),
            ("error", err),
        ]));
    }

    fn send(&self, id: Value, reply: Reply) {
        match reply {
            Reply::Result(r) => self.send_result(id, r),
            Reply::Error(code, msg, data) => self.send_error(id, code, msg, data),
            Reply::None => {}
        }
    }

    // ---- threads ----

    /// Run `f` on a new thread counted as in flight. On failure to spawn,
    /// answers `id` (if any) with an internal error and returns false.
    fn spawn_tracked(
        self: &Arc<Self>,
        what: &str,
        id: Option<Value>,
        f: impl FnOnce() + Send + 'static,
    ) -> bool {
        *lock(&self.active) += 1;
        let guard = ActiveGuard(self.clone());
        let spawned = thread::Builder::new()
            .name(format!("mh-{what}"))
            .spawn(move || {
                let _guard = guard;
                f();
            });
        if let Err(e) = spawned {
            log(&format!("cannot start a thread for {what}: {e}"));
            if let Some(id) = id {
                self.send_error(
                    id,
                    INTERNAL_ERROR,
                    format!("cannot start a thread for {what}: {e}"),
                    None,
                );
            }
            return false;
        }
        true
    }

    // ---- catalog ----

    /// Rebuild the catalog from the slots; true when it changed.
    fn rebuild(&self, st: &mut State) -> bool {
        let names: Vec<&str> = self.backends().iter().map(|b| b.name()).collect();
        let lists: Vec<(&str, &[Value])> = names
            .iter()
            .zip(st.slots.iter())
            .map(|(n, s)| (*n, s.tools.as_slice()))
            .collect();
        let (cat, notes) = Catalog::build(&self.cfg, &self.native_defs, &lists);
        for note in notes {
            if st.logged.insert(note.clone()) {
                log(&note);
            }
        }
        let changed = cat.json != st.catalog.json;
        // Short-list entries that match nothing, once every backend has
        // answered (an entry under a starting one may match yet).
        if st.slots.iter().all(|s| s.settled) {
            let down: Vec<(String, String)> = names
                .iter()
                .zip(&st.slots)
                .filter_map(|(n, s)| s.error.clone().map(|e| (n.to_string(), e)))
                .collect();
            let unmatched = cat.unmatched(&self.cfg, &down);
            let mut f = lock(&self.faults);
            if f.unmatched != unmatched {
                f.unmatched = unmatched;
                let copy = f.clone();
                drop(f);
                self.save_faults(&copy);
            }
        }
        st.catalog = cat;
        changed
    }

    /// Rebuild, and tell the client if the list changed after it has seen one.
    fn rebuild_and_notify(&self, st: &mut State) {
        if self.rebuild(st) && st.initialized && st.listed && !self.closing.load(Ordering::SeqCst) {
            self.write(&Value::obj(vec![
                ("jsonrpc", Value::str("2.0")),
                ("method", Value::str("notifications/tools/list_changed")),
            ]));
        }
    }

    /// Mark a fetch of backend `i` as running; returns its generation.
    /// Called with the state lock held, so two callers never both start one.
    fn begin_fetch(st: &mut State, i: usize) -> u64 {
        let slot = &mut st.slots[i];
        slot.generation += 1;
        slot.fetching = true;
        slot.generation
    }

    /// Begin a fetch of backend `i` and run it on a thread of its own.
    fn spawn_fetch(self: &Arc<Self>, st: &mut State, i: usize, start_first: bool, what: &str) {
        let generation = Self::begin_fetch(st, i);
        let s = self.clone();
        let name = format!("mh-{what}-{}", self.backends()[i].name());
        let spawned = thread::Builder::new()
            .name(name)
            .spawn(move || s.run_fetch(i, generation, start_first));
        if let Err(e) = spawned {
            let slot = &mut st.slots[i];
            slot.settled = true;
            slot.fetching = false;
            slot.error = Some(format!("cannot start a thread: {e}"));
            slot.failures += 1;
            slot.retry_at = Some(Instant::now() + backoff(slot.failures));
            self.state_cv.notify_all();
        }
    }

    /// Fetch one backend's tools (starting it first when asked) and fold
    /// the result into the catalog. Never called with the state lock held.
    fn run_fetch(self: &Arc<Self>, i: usize, generation: u64, start_first: bool) {
        let b = self.backends()[i].clone();
        let res = if self.closing.load(Ordering::SeqCst) {
            Err(CallError::Unavailable(
                "the harness is shutting down".into(),
            ))
        } else {
            catch_unwind(AssertUnwindSafe(|| {
                if start_first {
                    b.start().and_then(|_| b.list_tools())
                } else {
                    b.list_tools()
                }
            }))
            .unwrap_or_else(|p| {
                Err(CallError::Unavailable(format!(
                    "it panicked while starting or listing tools: {}",
                    panic_text(p.as_ref())
                )))
            })
        };
        let mut st = lock(&self.state);
        if st.slots[i].generation != generation {
            // A newer fetch is running; it reports and clears `fetching`.
            return;
        }
        let slot = &mut st.slots[i];
        slot.settled = true;
        slot.fetching = false;
        let dirty = std::mem::take(&mut slot.dirty);
        match res {
            Ok(tools) => {
                // What it listed, for the hooks' hints (a tool switched off
                // through its group is missing here): `mh_core::offered`.
                if let Some(dir) = &self.data_dir {
                    let listed: Vec<String> = tools
                        .iter()
                        .filter_map(|t| t.get("name").and_then(Value::as_str))
                        .map(|n| self.cfg.exposed_name(b.name(), n))
                        .collect();
                    let disabled = self.cfg.disabled_in(b.name());
                    if let Err(e) = mh_core::offered::save(dir, b.name(), &disabled, &listed) {
                        log(&e);
                    }
                }
                slot.tools = tools;
                slot.error = None;
                slot.failures = 0;
                slot.retry_at = None;
                // Its tools changed while this fetch ran: list them again.
                if dirty && !self.closing.load(Ordering::SeqCst) {
                    self.spawn_fetch(&mut st, i, false, "refetch");
                }
            }
            Err(e) => {
                let msg = match e {
                    CallError::Unavailable(s) | CallError::Timeout(s) => s,
                    other => other.to_string(),
                };
                log(&format!("backend {:?}: {msg}", b.name()));
                slot.error = Some(msg);
                slot.failures += 1;
                slot.retry_at = Some(Instant::now() + backoff(slot.failures));
            }
        }
        self.rebuild_and_notify(&mut st);
        self.state_cv.notify_all();
    }

    /// Retries failed backends with backoff, [`AUTO_RETRIES`] times in a
    /// row each, so a backend whose first start failed (a slow first launch,
    /// say) comes back and the client gets `list_changed`. Ends on shutdown.
    fn retry_loop(self: &Arc<Self>) {
        let mut st = lock(&self.state);
        loop {
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            let now = Instant::now();
            let mut next: Option<Instant> = None;
            for i in 0..st.slots.len() {
                let slot = &st.slots[i];
                if !slot.failed() || slot.fetching || slot.failures > AUTO_RETRIES {
                    continue;
                }
                let Some(at) = slot.retry_at else { continue };
                let at = if at <= now {
                    self.spawn_fetch(&mut st, i, true, "retry");
                    // A thread that could not be spawned set a new retry time.
                    let slot = &st.slots[i];
                    match slot.retry_at {
                        Some(at) if !slot.fetching => at,
                        _ => continue,
                    }
                } else {
                    at
                };
                next = Some(next.map_or(at, |n| n.min(at)));
            }
            st = match next {
                Some(at) => {
                    self.state_cv
                        .wait_timeout(st, at.saturating_duration_since(Instant::now()))
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => self.state_cv.wait(st).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// On `tools/list`: start a fetch of every failed backend whose backoff
    /// has passed; a success sends `list_changed`.
    fn retry_failed(self: &Arc<Self>, st: &mut State) {
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        let now = Instant::now();
        for i in 0..st.slots.len() {
            let slot = &st.slots[i];
            if slot.failed() && !slot.fetching && slot.retry_at.is_none_or(|at| at <= now) {
                self.spawn_fetch(st, i, true, "retry");
            }
        }
    }

    /// The backend a name falls under by its `<backend>_` prefix (the
    /// longest match).
    fn owner_of(&self, name: &str) -> Option<usize> {
        self.backends()
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                name.strip_prefix(b.name())
                    .is_some_and(|r| r.starts_with('_'))
            })
            .max_by_key(|(_, b)| b.name().len())
            .map(|(i, _)| i)
    }

    /// For a name not in the catalog: the backend it falls under, when that
    /// backend is starting or failed, so a fetch may still bring the tool;
    /// with the slot's generation now and whether a fetch is running now.
    fn recoverable(&self, name: &str) -> Option<(usize, u64, bool)> {
        let i = self.owner_of(name)?;
        let st = lock(&self.state);
        let slot = &st.slots[i];
        let busy = !slot.settled || slot.fetching;
        (busy || slot.error.is_some()).then_some((i, slot.generation, busy))
    }

    /// For a call to a name under backend `i` that is not in the catalog
    /// (when it arrived, the slot had `generation`, and `busy` said whether
    /// a fetch was running): wait for running fetches; when none has run
    /// since the call arrived and the backend is failed, fetch (starting
    /// it) once; then look the name up again. A call that waited on a
    /// fetch takes that fetch's result. All of it within one deadline; it
    /// stops when the call is cancelled.
    fn fetch_for_call(
        self: &Arc<Self>,
        i: usize,
        generation: u64,
        busy: bool,
        name: &str,
        token: &CancelToken,
    ) -> Found {
        let deadline = Instant::now() + CALL_FETCH_WAIT;
        let mut fetched = busy;
        let mut st = lock(&self.state);
        loop {
            if let Some(t) = st.catalog.targets.get(name) {
                return Found::Target(t.clone());
            }
            if token.is_cancelled() {
                return Found::Cancelled;
            }
            let now = Instant::now();
            if self.closing.load(Ordering::SeqCst) || now >= deadline {
                return Found::Unknown;
            }
            let slot = &st.slots[i];
            if slot.fetching || !slot.settled {
                st = self
                    .state_cv
                    .wait_timeout(st, deadline - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            }
            // Up and the tool is not there, or a fetch ran since the call
            // arrived and its result stands: nothing more to fetch.
            if slot.error.is_none() || fetched || slot.generation != generation {
                return Found::Unknown;
            }
            fetched = true;
            // On its own thread, so this call waits on it like any other
            // and a cancel ends the wait at once (starting a backend can
            // take its whole handshake limit). A newer fetch may supersede
            // this one; the loop waits for that too.
            self.spawn_fetch(&mut st, i, true, "call");
        }
    }

    fn on_event(self: &Arc<Self>, name: &str, ev: BackendEvent) {
        match ev {
            BackendEvent::Relay(msg) => {
                if self.closing.load(Ordering::SeqCst) || self.below_log_level(&msg) {
                    return;
                }
                self.write(&msg);
            }
            BackendEvent::ToolsChanged => {
                let Some(i) = self.index_of(name) else { return };
                if self.closing.load(Ordering::SeqCst) {
                    return;
                }
                let mut st = lock(&self.state);
                if st.slots[i].fetching {
                    // Coalesced: the running fetch lists again when it ends.
                    st.slots[i].dirty = true;
                } else {
                    // Not on the backend's own thread: list_tools waits for it.
                    self.spawn_fetch(&mut st, i, false, "refetch");
                }
            }
            BackendEvent::Exited(why) => {
                let Some(i) = self.index_of(name) else { return };
                log(&format!("backend {name:?} exited: {why}"));
                // Its jobs ended with it (the shutdown path records its own).
                if !self.closing.load(Ordering::SeqCst) {
                    for id in self.jobs.open_of(i) {
                        self.finish_job(
                            i,
                            &id,
                            "lost",
                            format!(
                                "{name} stopped before the job ended ({}); its result is gone. Run it again.",
                                jobs::clip(&why, 120)
                            ),
                        );
                    }
                }
                let mut st = lock(&self.state);
                // Its tools stay listed: the next call starts it again.
                st.slots[i].exited = Some(why);
                self.rebuild_and_notify(&mut st);
            }
        }
    }

    // ---- requests ----

    fn handle_line(self: &Arc<Self>, line: &str) {
        let msg = match mh_json::parse(line) {
            Ok(v) => v,
            Err(e) => {
                // Answer the request it was, when its id can be found, so
                // the client is not left waiting for a reply.
                let id = mh_json::find_id(line).unwrap_or(Value::Null);
                return self.send_error(id, PARSE_ERROR, format!("parse error: {e}"), None);
            }
        };
        let pairs = match &msg {
            Value::Object(_) => &msg,
            Value::Array(_) => {
                return self.send_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "invalid request: batches are not supported; send one message per line".into(),
                    None,
                )
            }
            _ => {
                return self.send_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "invalid request: expected an object".into(),
                    None,
                )
            }
        };
        let id = pairs.get("id").cloned();
        let method = match pairs.get("method") {
            Some(Value::Str(m)) => m.clone(),
            Some(_) => {
                return self.send_error(
                    id.unwrap_or(Value::Null),
                    INVALID_REQUEST,
                    "invalid request: method must be a string".into(),
                    None,
                )
            }
            // A response (to a request we never sent): ignore.
            None if pairs.get("result").is_some() || pairs.get("error").is_some() => return,
            None => {
                return self.send_error(
                    id.unwrap_or(Value::Null),
                    INVALID_REQUEST,
                    "invalid request: no method, and not a response (no result or error)".into(),
                    None,
                )
            }
        };
        let params = pairs.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            return self.on_notification(&method, &params);
        };
        match method.as_str() {
            "initialize" => self.on_initialize(id, &params),
            "ping" => self.send_result(id, Value::obj(vec![])),
            "tools/list" => self.on_list(id, &params),
            "tools/call" => self.on_call(id, &params),
            "logging/setLevel" => self.on_set_level(id, &params),
            other => self.send_error(
                id,
                METHOD_NOT_FOUND,
                format!("method not found: {other}"),
                None,
            ),
        }
    }

    /// A relayed `notifications/message` below the level the client set.
    fn below_log_level(&self, msg: &Value) -> bool {
        if msg.get("method").and_then(Value::as_str) != Some("notifications/message") {
            return false;
        }
        let level = msg
            .get("params")
            .and_then(|p| p.get("level"))
            .and_then(Value::as_str)
            .and_then(|l| LOG_LEVELS.iter().position(|x| *x == l));
        level.is_some_and(|l| l < self.log_min.load(Ordering::SeqCst))
    }

    fn on_set_level(&self, id: Value, params: &Value) {
        let level = params.get("level").and_then(Value::as_str);
        match level.and_then(|l| LOG_LEVELS.iter().position(|x| *x == l)) {
            Some(l) => {
                self.log_min.store(l, Ordering::SeqCst);
                self.send_result(id, Value::obj(vec![]));
            }
            None => self.send_error(
                id,
                INVALID_PARAMS,
                format!(
                    "logging/setLevel: params.level must be one of {}",
                    LOG_LEVELS.join(", ")
                ),
                None,
            ),
        }
    }

    fn on_notification(&self, method: &str, params: &Value) {
        if method == "notifications/cancelled" {
            if let Some(req) = params.get("requestId") {
                let token = lock(&self.inflight).get(&req.to_json()).cloned();
                if let Some(token) = token {
                    token.cancel();
                    // Wake a call waiting on a fetch; under the state lock,
                    // so it cannot miss this between its check and its wait.
                    let _st = lock(&self.state);
                    self.state_cv.notify_all();
                }
            }
        }
    }

    fn on_initialize(&self, id: Value, params: &Value) {
        let asked = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("");
        let version = PROTOCOL_VERSIONS
            .iter()
            .find(|v| **v == asked)
            .copied()
            .unwrap_or(DEFAULT_PROTOCOL);
        let result = Value::obj(vec![
            ("protocolVersion", Value::str(version)),
            (
                "capabilities",
                Value::obj(vec![
                    (
                        "tools",
                        Value::obj(vec![("listChanged", Value::Bool(true))]),
                    ),
                    // Backends' notifications/message are relayed.
                    ("logging", Value::obj(vec![])),
                ]),
            ),
            (
                "serverInfo",
                Value::obj(vec![
                    ("name", Value::str("mem-harness")),
                    ("version", Value::str(env!("CARGO_PKG_VERSION"))),
                ]),
            ),
            ("instructions", Value::str(self.instructions.clone())),
        ]);
        lock(&self.state).initialized = true;
        self.send_result(id, result);
    }

    fn all_settled(st: &State) -> bool {
        st.slots.iter().all(|s| s.settled)
    }

    fn reply_list(self: &Arc<Self>, id: Value) {
        let mut st = lock(&self.state);
        st.listed = true;
        let result = Value::obj(vec![("tools", Value::Array(st.catalog.listed.clone()))]);
        // Written under the state lock so no list_changed can overtake it.
        self.send_result(id, result);
        self.retry_failed(&mut st);
    }

    fn on_list(self: &Arc<Self>, id: Value, params: &Value) {
        if let Some(c) = params.get("cursor").filter(|c| !c.is_null()) {
            return self.send_error(
                id,
                INVALID_PARAMS,
                format!(
                    "tools/list: unknown cursor {}; this server lists every tool on one page and never issues a cursor",
                    c.to_json()
                ),
                None,
            );
        }
        let deadline = self.started + LIST_WAIT;
        if Self::all_settled(&lock(&self.state)) || Instant::now() >= deadline {
            return self.reply_list(id);
        }
        let s = self.clone();
        self.spawn_tracked("tools-list", Some(id.clone()), move || {
            let mut st = lock(&s.state);
            while !Self::all_settled(&st) && !s.closing.load(Ordering::SeqCst) {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                st = s
                    .state_cv
                    .wait_timeout(st, deadline - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            drop(st);
            s.reply_list(id);
        });
    }

    fn on_call(self: &Arc<Self>, id: Value, params: &Value) {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return self.send_error(
                id,
                INVALID_PARAMS,
                "tools/call: params.name must be a string".into(),
                None,
            );
        };
        let mut name = name.to_string();
        let mut arguments = match params.get("arguments") {
            None | Some(Value::Null) => Value::obj(vec![]),
            Some(a) => a.clone(),
        };
        let mut target = lock(&self.state).catalog.targets.get(&name).cloned();
        // harness_call: from here on the call is the named tool's own, so
        // it gets everything a direct call gets (the fetch of a starting
        // backend, cancellation, counts under its name, the seal feed,
        // the job watch, the init hint, the same errors).
        if target == Some(Target::Call) {
            match unwrap_call(&arguments) {
                Ok((tool, args)) => {
                    name = tool;
                    arguments = args;
                    target = lock(&self.state).catalog.targets.get(&name).cloned();
                }
                Err(BadCall::InvalidParams(why)) => {
                    self.count("harness", text::CALL_TOOL, true);
                    return self.send_error(id, INVALID_PARAMS, why, None);
                }
                Err(BadCall::BadTool(why)) => {
                    self.count("harness", text::CALL_TOOL, true);
                    let r = text::text_result(text::bad_call(&why), true);
                    return self.send_result(id, r);
                }
            }
        }
        let name = name.as_str();
        // Not in the catalog: when it falls under a backend that is
        // starting or failed, the call thread fetches its tools first.
        let pending = match target {
            Some(t) => Ok(t),
            None => match self.recoverable(name) {
                Some(i) => Err(i),
                None => {
                    let msg = self.unknown_tool(name);
                    return self.send_error(id, INVALID_PARAMS, msg, None);
                }
            },
        };
        let meta = params.get("_meta").cloned();
        let key = id.to_json();
        let token = CancelToken::new();
        {
            let mut inflight = lock(&self.inflight);
            if inflight.contains_key(&key) {
                drop(inflight);
                return self.send_error(
                    id,
                    INVALID_REQUEST,
                    format!(
                        "invalid request: id {key} is already used by a request still in flight; \
                         use a new id for each request"
                    ),
                    None,
                );
            }
            inflight.insert(key.clone(), token.clone());
        }
        let s = self.clone();
        let name = name.to_string();
        let k = key.clone();
        let spawned = self.spawn_tracked(&format!("call-{name}"), Some(id.clone()), move || {
            let reply = catch_unwind(AssertUnwindSafe(|| {
                let found = match pending {
                    Ok(t) => Found::Target(t),
                    Err((i, generation, busy)) => {
                        s.fetch_for_call(i, generation, busy, &name, &token)
                    }
                };
                match found {
                    _ if token.is_cancelled() => Reply::None,
                    Found::Target(t) => s.call(&name, t, arguments, meta, &token),
                    Found::Unknown => Reply::Error(INVALID_PARAMS, s.unknown_tool(&name), None),
                    Found::Cancelled => Reply::None,
                }
            }))
            .unwrap_or_else(|p| {
                Reply::Result(text::text_result(
                    format!(
                        "{name} failed: the harness panicked: {}",
                        panic_text(p.as_ref())
                    ),
                    true,
                ))
            });
            lock(&s.inflight).remove(&k);
            if !token.is_cancelled() {
                s.send(id, reply);
            }
        });
        if !spawned {
            lock(&self.inflight).remove(&key);
        }
    }

    fn call(
        self: &Arc<Self>,
        name: &str,
        target: Target,
        arguments: Value,
        meta: Option<Value>,
        token: &CancelToken,
    ) -> Reply {
        let native = |r: Result<Value, String>| match r {
            Ok(v) => Reply::Result(v),
            Err(t) => Reply::Result(text::text_result(t, true)),
        };
        let reply = match target {
            Target::Status => Reply::Result(text::text_result(self.status_json().to_json(), false)),
            Target::Ask => native(self.run_ask(&arguments)),
            Target::Template => native(self.run_template(&arguments)),
            Target::LintBrief => native(self.run_lint(&arguments)),
            // Unwrapped in on_call; only a call naming itself gets here.
            Target::Call => native(Err(text::bad_call("it cannot call itself"))),
            Target::Native(i) => {
                let run = self.natives[i].run.clone();
                match catch_unwind(AssertUnwindSafe(|| run(arguments))) {
                    Ok(r) => native(r),
                    Err(_) => Reply::Result(text::text_result(
                        format!("{name} failed: the harness tool panicked"),
                        true,
                    )),
                }
            }
            Target::Backend(i, tool) => {
                return self.call_backend(name, i, &tool, arguments, meta, token)
            }
        };
        self.count("harness", name, reply_failed(&reply));
        reply
    }

    /// Keep one call of `backend` in the standing faults; a failed one
    /// with its tool, agent, arguments' shape and error (saved at once).
    fn note_call(&self, backend: &str, tool: &str, agent: &str, shape: &str, reply: &Reply) {
        let failure =
            reply_failed(reply).then(|| Failure::shaped(tool, agent, shape, &reply_error(reply)));
        let failed = failure.is_some();
        let copy = {
            let mut f = lock(&self.faults);
            f.count(backend, failure);
            failed.then(|| f.clone())
        };
        if let Some(copy) = copy {
            self.save_faults(&copy);
        }
    }

    /// Write the standing faults to the harness folder (when there is one).
    fn save_faults(&self, f: &Faults) {
        if let Some(dir) = &self.data_dir {
            if let Err(e) = faults::save(dir, f) {
                log(&e);
            }
        }
    }

    fn call_backend(
        self: &Arc<Self>,
        name: &str,
        i: usize,
        tool: &str,
        arguments: Value,
        meta: Option<Value>,
        token: &CancelToken,
    ) -> Reply {
        let b = self.backends()[i].clone();
        let mut arguments = arguments;
        self.fix_array_strings(name, &mut arguments);
        // For the standing faults: who the arguments name and their shape.
        let fault_agent = seals::agent_of(&arguments, "");
        let fault_shape = faults::shape(&arguments);
        // Job calls and chisel diff_impact need their arguments after the reply.
        let bare = self.bare_name(b.name(), tool);
        let job_args =
            matches!(bare, "job_status" | "cancel_job" | "diff_impact").then(|| arguments.clone());
        // A Libellus or Relatum write: its seals go to the hub afterwards.
        let feed_for = (seals::fed(b.name(), bare) && self.feed_on())
            .then(|| seals::agent_of(&arguments, &self.cfg.main_agent));
        let reply = {
            let res = catch_unwind(AssertUnwindSafe(|| {
                b.call_tool(tool, arguments, meta, token)
            }));
            let res = match res {
                Ok(r) => r,
                Err(p) => {
                    return Reply::Result(text::text_result(
                        text::panicked(name, b.name(), &panic_text(p.as_ref())),
                        true,
                    ))
                }
            };
            match res {
                Ok(mut v) => {
                    if !token.is_cancelled() {
                        self.after_reply(i, bare, name, job_args.as_ref(), &v);
                    }
                    if let (Some(agent), false) = (feed_for, result_failed(&v)) {
                        self.feed_seals(name, i, tool, bare, agent, &v);
                    }
                    if result_failed(&v) {
                        self.add_init_hint(b.name(), name, &mut v);
                    }
                    Reply::Result(v)
                }
                Err(CallError::Rpc {
                    code,
                    message,
                    data,
                }) => Reply::Error(code, message, data),
                Err(CallError::Unavailable(why)) if self.closing.load(Ordering::SeqCst) => {
                    Reply::Result(text::text_result(
                        text::shutting_down(name, b.name(), &why),
                        true,
                    ))
                }
                Err(CallError::Unavailable(why)) => Reply::Result(text::text_result(
                    text::unavailable(name, b.name(), &why),
                    true,
                )),
                Err(CallError::Timeout(why)) => {
                    Reply::Result(text::text_result(text::timeout(name, b.name(), &why), true))
                }
                Err(CallError::Cancelled) => Reply::None,
            }
        };
        if !matches!(reply, Reply::None) {
            self.count(b.name(), name, reply_failed(&reply));
            self.note_call(b.name(), name, &fault_agent, &fault_shape, &reply);
        }
        reply
    }

    /// A JSON array sent as a string where the tool's schema wants an array
    /// (`{"ids": "[\"a\", \"b\"]"}`, as some hosts send one) is read as the
    /// array. A field report: 106 of a session's failed `relatum_get` calls
    /// were this. Any other value is left as it is, for the tool to judge.
    fn fix_array_strings(&self, name: &str, args: &mut Value) {
        let props = {
            let st = lock(&self.state);
            let Some(def) = st
                .catalog
                .tools
                .iter()
                .find(|t| t.get("name").and_then(Value::as_str) == Some(name))
            else {
                return;
            };
            let Some(Value::Object(props)) =
                def.get("inputSchema").and_then(|s| s.get("properties"))
            else {
                return;
            };
            props.clone()
        };
        for (key, schema) in &props {
            if !wants_array(schema) || wants_string(schema) {
                continue;
            }
            let Some(Value::Str(text)) = args.get(key) else {
                continue;
            };
            let t = text.trim();
            if !t.starts_with('[') {
                continue;
            }
            if let Ok(list @ Value::Array(_)) = mh_json::parse(t) {
                args.set(key, list);
            }
        }
    }

    // ---- the registry feed (Sigillum wiring) ----

    /// The feed runs when a hub is configured and its `seals` group (or
    /// `seal_put`) is not switched off.
    fn feed_on(&self) -> bool {
        self.index_of(seals::HUB).is_some()
            && !self
                .cfg
                .disabled_in(seals::HUB)
                .iter()
                .any(|d| d.eq_ignore_ascii_case("seals") || d.eq_ignore_ascii_case(seals::SEAL_PUT))
    }

    /// Why the hub (backend `h`) lists no `seal_put`, with the fix: a hub
    /// older than 1.5.0 has none; otherwise it is switched off, by the
    /// project's `AGENTS.md` allow-list (which the harness widens when it
    /// starts the hub, so a hub started before that file changed needs a
    /// restart) or by the hub's variables in the harness's config.
    fn why_no_seal_put(&self, h: usize) -> String {
        let version = self.backends()[h]
            .status()
            .server_info
            .and_then(|i| i.get("version").and_then(Value::as_str).map(str::to_string));
        let old = version
            .as_deref()
            .and_then(mh_hooks::ready::parse_version)
            .is_some_and(|v| v < (1, 5, 0));
        if old {
            return format!(
                "the hub ({}) is older than 1.5.0, which added seal_put; upgrade CoordinationHub",
                version.unwrap_or_default()
            );
        }
        // Ask `coordinationhub ready --json` if available: Hub 1.8+ reports
        // `tools.groups_off` with the exact `enable` instruction.
        if let (Some(root), Some(spec)) = (self.project.as_deref(), self.cfg.backend(seals::HUB)) {
            if let Some((argv, env)) = mh_hooks::ready::command_for(&self.cfg, spec, root) {
                let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
                let res =
                    mh_hooks::run_command_env(&argv[0], &args, root, Duration::from_secs(3), &env);
                let rd = mh_hooks::ready::parse(seals::HUB, &argv[0], "", res);
                if let Some((_, enable)) = rd.groups_off.iter().find(|(g, _)| g == "seals") {
                    if !enable.is_empty() {
                        return format!("the hub's seals group is switched off: {enable}");
                    }
                }
            }
        }
        let allow = self.project.as_deref().and_then(|root| {
            let md = mh_core::agents_md::read(root)?;
            mh_core::agents_md::allow_list(&md, mh_core::config::SEAL_HUB_AGENTS_NAME)
        });
        match allow {
            Some(list) if !list.iter().any(|n| n == "all" || n == "seals" || n == seals::SEAL_PUT) => format!(
                "the hub's seals group is switched off: the project's AGENTS.md agent-tools line \"coordinationhub: tools {}\" leaves it out. The harness adds seal_put when it starts the hub; restart the session (or add seals to that line)",
                list.join(", ")
            ),
            _ => "the hub lists no seal_put although the harness's config leaves it on: COORDINATIONHUB_TOOLS or COORDINATIONHUB_DISABLE in the hub's env (harness.json backends) switches it off; see harness_status, backends.hub".to_string(),
        }
    }

    /// Note a feed problem: counted for `harness_status`, logged once per
    /// distinct text.
    fn feed_failed(&self, tool: &str, why: String) {
        let line = format!("{tool}: seals not recorded in the hub: {why}");
        {
            let mut st = lock(&self.seal_stats);
            st.failed += 1;
            st.last_error = Some(line.clone());
        }
        let copy = {
            let mut f = lock(&self.faults);
            f.seal_feed.failed += 1;
            f.seal_feed.last_error = line.clone();
            f.seal_feed.at = inbox::utc_now();
            f.clone()
        };
        self.save_faults(&copy);
        if lock(&self.state).logged.insert(line.clone()) {
            log(&line);
        }
    }

    /// After a successful write of `tool` (exposed name) for `agent`: send
    /// every `{ref, stamp}` in its reply to the hub's `seal_put`, each in
    /// the state the reply gives it (open, done, superseded; see
    /// [`seals::plan`]), on a thread of its own. Notes the reply names
    /// without their state (a batch's items, `retired` ids, a lane's or a
    /// keep's `ids`) are read first with the backend's own `get` (`own` is
    /// the backend's name of the tool called, `bare` without its prefix).
    /// The reply itself is already made and is never changed.
    fn feed_seals(
        self: &Arc<Self>,
        tool: &str,
        backend: usize,
        own: &str,
        bare: &str,
        agent: String,
        reply: &Value,
    ) {
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        let Some(feed) = jobs::payload(reply)
            .map(|p| seals::plan(self.backends()[backend].name(), bare, &p, &agent))
        else {
            return;
        };
        let Some(h) = self.index_of(seals::HUB).filter(|_| !feed.is_empty()) else {
            return;
        };
        // A hub that listed its tools without seal_put: say why.
        let missing = {
            let st = lock(&self.state);
            let slot = &st.slots[h];
            slot.settled
                && slot.error.is_none()
                && !slot
                    .tools
                    .iter()
                    .any(|t| t.get("name").and_then(Value::as_str) == Some(seals::SEAL_PUT))
        };
        if missing {
            let why = self.why_no_seal_put(h);
            return self.feed_failed(tool, why);
        }
        let get = format!("{}get", own.strip_suffix(bare).unwrap_or(""));
        let s = self.clone();
        let tool = tool.to_string();
        let turn = {
            let mut q = lock(&self.feed_turn.0);
            q.next += 1;
            FeedTurn(self.feed_turn.clone(), q.next - 1)
        };
        self.spawn_tracked("seal-feed", None, move || {
            // After the feeds of earlier writes; the turn passes on when
            // `turn` drops, whatever happens here.
            turn.wait();
            let mut items = feed.items;
            if !feed.fetch.is_empty() {
                let lib = s.backends()[backend].clone();
                for f in &feed.fetch {
                    if s.closing.load(Ordering::SeqCst) {
                        return;
                    }
                    let args = Value::obj(vec![
                        ("agent", Value::str(f.agent.clone())),
                        ("id", Value::str(f.id.clone())),
                    ]);
                    let got = catch_unwind(AssertUnwindSafe(|| {
                        lib.call_tool(&get, args, None, &CancelToken::new())
                    }));
                    match got {
                        Ok(Ok(v)) if !result_failed(&v) => {
                            let seal =
                                jobs::payload(&v).and_then(|n| seals::seal_of(&n, f.by.as_deref()));
                            let fresh = seal
                                .filter(|i| !items.iter().any(|x| x.get("ref") == i.get("ref")));
                            items.extend(fresh);
                        }
                        Ok(Ok(v)) => s.feed_failed(
                            &tool,
                            format!("{get} {}: {}", f.id, first_text(&v).trim()),
                        ),
                        Ok(Err(e)) => s.feed_failed(&tool, format!("{get} {}: {e}", f.id)),
                        Err(p) => s.feed_failed(
                            &tool,
                            format!("{get} {} panicked: {}", f.id, panic_text(p.as_ref())),
                        ),
                    }
                }
            }
            if items.is_empty() {
                return;
            }
            let n = items.len() as u64;
            let args = Value::obj(vec![
                ("agent_id", Value::str(agent)),
                ("items", Value::Array(items)),
            ]);
            let hub = s.backends()[h].clone();
            let res = catch_unwind(AssertUnwindSafe(|| {
                hub.call_tool(seals::SEAL_PUT, args, None, &CancelToken::new())
            }));
            match res {
                Ok(Ok(v)) if !result_failed(&v) => {
                    {
                        let mut st = lock(&s.seal_stats);
                        st.fed += 1;
                        st.sealed += n;
                    }
                    let mut f = lock(&s.faults);
                    f.seal_feed.fed += 1;
                    f.seal_feed.sealed += n;
                }
                Ok(Ok(v)) => {
                    let why = first_text(&v);
                    let why = if why.trim().is_empty() {
                        "the hub answered isError with no text".to_string()
                    } else {
                        why
                    };
                    s.feed_failed(&tool, why)
                }
                Ok(Err(e)) => s.feed_failed(&tool, e.to_string()),
                Err(p) => s.feed_failed(&tool, format!("panicked: {}", panic_text(p.as_ref()))),
            }
        });
    }

    /// A backend's own tool name without its `strip_prefix`.
    fn bare_name<'a>(&self, backend: &str, tool: &'a str) -> &'a str {
        let strip = self
            .cfg
            .backend(backend)
            .map(|b| b.strip_prefix.as_str())
            .unwrap_or("");
        if strip.is_empty() {
            tool
        } else {
            tool.strip_prefix(strip).unwrap_or(tool)
        }
    }

    // ---- usage counts ----

    fn count(&self, backend: &str, tool: &str, failed: bool) {
        let save = {
            let mut c = lock(&self.counts);
            let e = c.by.entry(backend.to_string()).or_default();
            e.0 += 1;
            if failed {
                e.1 += 1;
            }
            *e.2.entry(tool.to_string()).or_default() += 1;
            if c.last_save.elapsed() >= self.usage_every {
                c.last_save = Instant::now();
                Some(c.session(false))
            } else {
                None
            }
        };
        if let (Some(s), Some(dir)) = (save, &self.data_dir) {
            if let Err(e) = usage::save(&usage::dir(dir), &s) {
                log(&e);
            }
        }
    }

    fn save_usage(&self, ended: bool) {
        let Some(dir) = &self.data_dir else { return };
        if ended {
            let copy = lock(&self.faults).clone();
            self.save_faults(&copy);
        }
        let s = lock(&self.counts).session(ended);
        if let Err(e) = usage::save(&usage::dir(dir), &s) {
            log(&e);
        }
    }

    /// The standing faults for `harness_status`: per backend that failed,
    /// its counts (across restarts of the server) and last failed calls,
    /// and the lines the brief carries.
    fn failures_json(&self) -> Value {
        let f = lock(&self.faults).clone();
        let mut by = Value::obj(vec![]);
        for b in f.backends.iter().filter(|b| !b.last.is_empty()) {
            by.set(
                &b.name,
                Value::obj(vec![
                    ("calls", Value::int(b.calls as i64)),
                    ("errors", Value::int(b.errors as i64)),
                    (
                        "last",
                        Value::Array(
                            b.last
                                .iter()
                                .map(|l| {
                                    Value::obj(vec![
                                        ("tool", Value::str(l.tool.clone())),
                                        ("agent", Value::str(l.agent.clone())),
                                        ("args", Value::str(l.args.clone())),
                                        ("error", Value::str(l.error.clone())),
                                        ("at", Value::str(l.at.clone())),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ]),
            );
        }
        Value::obj(vec![
            ("by_backend", by),
            (
                "standing",
                Value::Array(
                    faults::brief_lines(&f)
                        .into_iter()
                        .map(|l| Value::str(l.trim_start_matches("- ").to_string()))
                        .collect(),
                ),
            ),
            (
                "note",
                Value::str("the last failed calls of each backend (arguments' shape, no values), kept across restarts of the server for 12 hours; standing faults are also in the main agent's brief"),
            ),
        ])
    }

    fn usage_json(&self) -> Value {
        let c = lock(&self.counts);
        let mut v = Value::obj(vec![]);
        for n in &c.order {
            let (calls, errors, _) = c.by.get(n).cloned().unwrap_or_default();
            v.set(
                n,
                Value::obj(vec![
                    ("calls", Value::int(calls as i64)),
                    ("errors", Value::int(errors as i64)),
                ]),
            );
        }
        v
    }

    // ---- native helpers ----

    fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
        args.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("give {key} as a non-empty string"))
    }

    fn run_ask(&self, args: &Value) -> Result<Value, String> {
        let q = Self::string_arg(args, "question")?;
        let (tools, listed): (HashMap<String, Value>, HashSet<String>) = {
            let st = lock(&self.state);
            (
                st.catalog
                    .tools
                    .iter()
                    .filter_map(|t| Some((t.get("name")?.as_str()?.to_string(), t.clone())))
                    .collect(),
                st.catalog.listed_names.clone(),
            )
        };
        Ok(text::text_result(
            assist::ask(&self.cfg, &tools, &|n: &str| listed.contains(n), q).to_json(),
            false,
        ))
    }

    fn run_template(&self, args: &Value) -> Result<Value, String> {
        let kind = Self::string_arg(args, "kind")?;
        let domain_packs: Vec<String> = args
            .get("domain_packs")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let inline_vc = args
            .get("verification_contract")
            .and_then(mh_core::contract::VerificationContract::from_value);
        let contract = inline_vc.or_else(|| {
            self.project.as_deref().and_then(|p| {
                mh_hooks::gates::load_verification_contract(p, self.data_dir.as_deref(), None)
            })
        });
        let on: HashSet<String> = lock(&self.state).catalog.targets.keys().cloned().collect();
        let mut text = assist::template_composed(
            &self.cfg,
            &|t: &str| on.contains(t),
            kind,
            &domain_packs,
            contract.as_ref(),
        )?;
        if self.cfg.brief.praxis_mode != "off" && on.contains("praxis_select") {
            if let Some(project) = self.project.as_deref() {
                if let Some(sec) = mh_hooks::praxis::template_section(&self.cfg, project, kind) {
                    text.push_str("\n\n");
                    text.push_str(&sec);
                }
            }
        }
        Ok(text::text_result(text, false))
    }

    fn run_lint(&self, args: &Value) -> Result<Value, String> {
        let brief = Self::string_arg(args, "text")?;
        let root = self
            .project
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .ok_or("no project folder to find the brief's files in")?;
        Ok(text::text_result(
            assist::lint_brief(&self.cfg, &root, brief).to_json(),
            false,
        ))
    }

    /// A failed call of a store tool whose store is missing (an older tool
    /// that does not create it on first write): name `harness_init`.
    fn add_init_hint(&self, backend: &str, name: &str, v: &mut Value) {
        let Some(project) = &self.project else { return };
        let Some(st) = self.cfg.stores.iter().find(|s| s.tool == backend) else {
            return;
        };
        if mh_hooks::stores::state(project, st) != mh_hooks::stores::State::Absent {
            return;
        }
        if let Some(Value::Array(items)) = v.get_mut("content") {
            items.push(Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(text::needs_init(name, &st.dir))),
            ]));
        }
    }

    // ---- jobs (contract C6) ----

    /// After a backend's reply reached the agent: a job it ended or
    /// cancelled itself is not announced; a job answered early is watched.
    fn after_reply(
        self: &Arc<Self>,
        i: usize,
        bare: &str,
        name: &str,
        args: Option<&Value>,
        v: &Value,
    ) {
        let p = jobs::payload(v);
        let gate_tool = match (self.backends()[i].name(), bare) {
            ("trammel", "verify_step") => Some("trammel_verify_step"),
            ("chisel", "record_result") => Some("chisel_record_result"),
            ("chisel", "diff_impact") => Some("chisel_diff_impact"),
            _ => None,
        };
        if let Some(tool_name) = gate_tool {
            mh_hooks::gates::observe_proxy_result(
                self.project.as_deref(),
                self.data_dir.as_deref(),
                tool_name,
                args,
                result_failed(v),
                p.as_ref(),
            );
        } else if bare == "diff_impact" && !result_failed(v) {
            if let (Some(dir), Some(vc)) = (
                self.data_dir.as_deref(),
                p.as_ref()
                    .and_then(mh_core::contract::VerificationContract::from_value),
            ) {
                mh_hooks::gates::save_verification_contract(dir, &vc);
            }
        }
        let arg_id = args.and_then(|a| a.get("job_id")).and_then(jobs::id_text);
        match bare {
            "job_status" => {
                let job = p.as_ref().and_then(jobs::job_of);
                let id = arg_id.or_else(|| job.as_ref().map(|j| j.0.clone()));
                let status = job.and_then(|j| j.1);
                if let (Some(id), Some(s)) = (id, status) {
                    if jobs::ended(&s).is_some() {
                        self.collected(i, &id);
                    }
                }
            }
            "cancel_job" => {
                if let Some(id) = arg_id {
                    self.collected(i, &id);
                }
            }
            _ => {
                let Some((id, status)) = p.as_ref().and_then(jobs::job_of) else {
                    return;
                };
                if jobs::running(status.as_deref()) && !result_failed(v) {
                    self.watch(i, &id, name);
                }
            }
        }
    }

    /// The agent has a job's end: no record, and none left in the inbox.
    fn collected(&self, i: usize, id: &str) {
        // With finish_job's write, so a record cannot land after this removal.
        let _g = lock(&self.inbox_lock);
        self.jobs.collect(i, id);
        if let Some(dir) = &self.data_dir {
            inbox::remove(&inbox::dir(dir), self.backends()[i].name(), id);
        }
    }

    /// The backend's own `job_status` name, when it lists one.
    fn status_tool_of(&self, i: usize) -> Option<String> {
        let b = self.backends()[i].name();
        let strip = self
            .cfg
            .backend(b)
            .map(|s| s.strip_prefix.clone())
            .unwrap_or_default();
        let st = lock(&self.state);
        let listed = |n: &str| {
            st.slots[i]
                .tools
                .iter()
                .any(|t| t.get("name").and_then(Value::as_str) == Some(n))
        };
        [format!("{strip}job_status"), "job_status".to_string()]
            .into_iter()
            .find(|n| listed(n))
    }

    /// Wait on job `id` of backend `i` on a thread of its own.
    fn watch(self: &Arc<Self>, i: usize, id: &str, tool: &str) {
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        let Some(status_tool) = self.status_tool_of(i) else {
            return;
        };
        let Some(token) = self.jobs.add(i, id, tool, inbox::utc_now()) else {
            return;
        };
        let me = self.clone();
        let id = id.to_string();
        let spawned = thread::Builder::new()
            .name(format!("mh-job-{}", self.backends()[i].name()))
            .spawn(move || me.watch_loop(i, &id, &status_tool, &token));
        if let Err(e) = spawned {
            log(&format!("cannot start a thread to wait on a job: {e}"));
        }
    }

    /// Sleep up to `d`, waking at shutdown or when `token` is cancelled.
    fn pause(&self, d: Duration, token: &CancelToken) {
        let end = Instant::now() + d;
        let mut st = lock(&self.state);
        loop {
            let now = Instant::now();
            if now >= end || self.closing.load(Ordering::SeqCst) || token.is_cancelled() {
                return;
            }
            // Short slices, so a cancel (which does not notify) is seen.
            let step = (end - now).min(Duration::from_millis(200));
            st = self
                .state_cv
                .wait_timeout(st, step)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Call the backend's `job_status` until the job ends, then record it.
    /// Ends quietly at shutdown (which records it as lost), on a cancel,
    /// or when the agent collected the job itself.
    fn watch_loop(&self, i: usize, id: &str, status_tool: &str, token: &CancelToken) {
        let b = self.backends()[i].clone();
        let deadline = Instant::now() + self.job_max;
        let mut with_wait = true;
        let mut failures = 0u32;
        loop {
            if self.closing.load(Ordering::SeqCst) || token.is_cancelled() {
                return;
            }
            if self.jobs.is_collected(i, id) {
                self.jobs.finish(i, id);
                return;
            }
            if Instant::now() >= deadline {
                let hours = self.job_max.as_secs() / 3600;
                return self.finish_job(
                    i,
                    id,
                    "unknown",
                    format!("still running after {hours} h; the harness stopped waiting on it"),
                );
            }
            let mut args = Value::obj(vec![("job_id", Value::str(id))]);
            if with_wait {
                args.set("waitSeconds", Value::int(self.job_wait_s as i64));
            }
            let asked = Instant::now();
            let res = catch_unwind(AssertUnwindSafe(|| {
                b.call_tool(status_tool, args, None, token)
            }))
            .unwrap_or_else(|p| Err(CallError::Unavailable(panic_text(p.as_ref()))));
            if self.closing.load(Ordering::SeqCst) || token.is_cancelled() {
                return;
            }
            match res {
                Ok(v) => {
                    let p = jobs::payload(&v);
                    let status = p.as_ref().and_then(|p| {
                        p.get("status")
                            .and_then(Value::as_str)
                            .map(str::to_ascii_lowercase)
                    });
                    if let Some(end) = status.as_deref().and_then(jobs::ended) {
                        let summary = p.as_ref().map(jobs::summary_of).unwrap_or_default();
                        return self.finish_job(i, id, end, summary);
                    }
                    if result_failed(&v) || status.is_none() {
                        // An older job_status may refuse waitSeconds: once
                        // without it; after that, a few tries, then give up.
                        if with_wait {
                            with_wait = false;
                            continue;
                        }
                        failures += 1;
                        if failures >= 3 {
                            let why = p
                                .as_ref()
                                .map(jobs::summary_of)
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| jobs::clip(&first_text(&v), 200));
                            return self.finish_job(
                                i,
                                id,
                                "unknown",
                                format!("the harness could not read the job's status: {why}"),
                            );
                        }
                    }
                }
                Err(CallError::Cancelled) => return,
                Err(CallError::Unavailable(why)) => {
                    return self.finish_job(
                        i,
                        id,
                        "lost",
                        format!(
                            "{} stopped before the job ended ({}); its result is gone. Run it again.",
                            b.name(),
                            jobs::clip(&why, 120)
                        ),
                    );
                }
                Err(CallError::Timeout(_)) => continue,
                Err(CallError::Rpc { message, .. }) => {
                    if with_wait {
                        with_wait = false;
                        continue;
                    }
                    return self.finish_job(i, id, "not_found", jobs::clip(&message, 200));
                }
            }
            // An answer that came back at once: do not spin.
            let spent = asked.elapsed();
            if spent < self.job_poll {
                self.pause(self.job_poll - spent, token);
            }
        }
    }

    /// Record job `id`'s end in the inbox, unless the agent collected it
    /// or it was already recorded; stop its watcher.
    fn finish_job(&self, i: usize, id: &str, status: &str, summary: String) {
        if let Some(t) = self.jobs.token(i, id) {
            t.cancel();
        }
        let status_tool = self.status_tool_of(i);
        // Held over the check and the write; see `collected`.
        let _g = lock(&self.inbox_lock);
        let Some((tool, started_at)) = self.jobs.finish(i, id) else {
            return;
        };
        let Some(dir) = &self.data_dir else { return };
        let backend = self.backends()[i].name().to_string();
        let status_tool = status_tool
            .map(|n| self.cfg.exposed_name(&backend, &n))
            .unwrap_or_default();
        let rec = inbox::Record {
            backend,
            job_id: id.to_string(),
            tool,
            status: status.to_string(),
            failed: inbox::is_failure(status),
            summary,
            status_tool,
            started_at,
            ended_at: inbox::utc_now(),
        };
        if let Err(e) = inbox::write(&inbox::dir(dir), &rec) {
            log(&e);
        }
    }

    /// The -32602 message for a name not in the catalog, with hints.
    fn unknown_tool(&self, name: &str) -> String {
        let mut msg = format!("unknown tool {name:?}");
        let mut prefixes: Vec<&str> = self.backends().iter().map(|b| b.name()).collect();
        prefixes.push("harness");
        let st = lock(&self.state);
        let similar = st.catalog.similar(name, &prefixes);
        if !similar.is_empty() {
            let list: Vec<String> = similar.iter().map(|s| format!("{s:?}")).collect();
            msg.push_str(&format!("; a similar tool exists: {}", list.join(", ")));
        }
        // Is it under a backend that failed, or hidden by the ownership table?
        let owner = self
            .backends()
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                name.strip_prefix(b.name())
                    .and_then(|r| r.strip_prefix('_'))
                    .map(|r| (i, b.name(), r))
            })
            .max_by_key(|(_, b, _)| b.len());
        if let Some((i, bname, rest)) = owner {
            let slot = &st.slots[i];
            if !slot.settled {
                msg.push_str(&format!(
                    "; backend {bname:?} is still starting, list tools again shortly"
                ));
            } else if let Some(err) = &slot.error {
                msg.push_str(&format!(
                    "; backend {bname:?} failed: {err} (see harness_status)"
                ));
            }
            for o in &self.cfg.ownership {
                if let Some(list) = o.disable.get(bname) {
                    if list.iter().any(|t| t == rest) {
                        msg.push_str(&format!(
                            "; it is disabled in {bname} because {:?} is owned by {}",
                            o.feature, o.owner
                        ));
                    }
                }
            }
        }
        msg
    }

    fn status_json(&self) -> Value {
        // Run before taking any lock: each check may take its time limit.
        let readiness = match &self.project {
            Some(root) => mh_hooks::ready::check(&self.cfg, root),
            None => Vec::new(),
        };
        let probatio_reviewer_tools: Vec<(String, String)> = readiness
            .iter()
            .find(|r| r.backend == "probatio")
            .map(|r| r.reviewer_tools.clone())
            .unwrap_or_default();
        let names: Vec<&str> = self.backends().iter().map(|b| b.name()).collect();
        let (slots, counts, hidden, ignored, read_only, listing) = {
            let st = lock(&self.state);
            // Backends that have not listed their tools: an entry of the
            // short list under one of them may match once it is up.
            let down: Vec<(String, String)> = names
                .iter()
                .zip(&st.slots)
                .filter_map(|(n, s)| {
                    let why = if !s.settled {
                        "still starting".to_string()
                    } else {
                        s.error.clone()?
                    };
                    Some((n.to_string(), why))
                })
                .collect();
            (
                st.slots.clone(),
                st.catalog.counts.clone(),
                st.catalog.hidden.clone(),
                st.catalog.ignored_disable.clone(),
                st.catalog.read_only_with_reviewer_tools(
                    &self.cfg,
                    &names,
                    &probatio_reviewer_tools,
                ),
                st.catalog.listing_value(&self.cfg, &down),
            )
        };
        let mut backends = Vec::new();
        let mut ledger: Vec<mh_core::contract::ToolLedgerEntry> = Vec::new();
        for (i, b) in self.backends().iter().enumerate() {
            // Asked without the state lock: a backend may hold its own lock
            // while it reports an event.
            let status = b.status();
            let slot = slots.get(i).cloned().unwrap_or_default();
            let state = if !slot.settled {
                "starting"
            } else if slot.error.is_some() {
                "failed"
            } else if status.up {
                "up"
            } else {
                "down"
            };
            let error = slot.error.clone().or(status.error.clone());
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
            let disabled = self
                .cfg
                .disabled_in(b.name())
                .into_iter()
                .map(Value::str)
                .collect();
            let ready_item = readiness.iter().find(|r| r.backend == b.name());
            let ready = ready_item.map(|r| r.to_value()).unwrap_or_else(|| {
                Value::obj(vec![
                    ("ready", Value::Null),
                    ("state", Value::str("unknown")),
                    (
                        "summary",
                        Value::str("unknown: the harness has no project folder to ask in"),
                    ),
                    ("fix", Value::Null),
                ])
            });
            let ver = status
                .server_info
                .as_ref()
                .and_then(|info| info.get("version"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let tool_count = counts.get(i).copied().unwrap_or(0);
            let (l_status, l_ev) = match state {
                "starting" => (
                    mh_core::contract::ToolStatus::NotRun,
                    "backend server still starting".to_string(),
                ),
                "failed" | "down" => {
                    let msg = error.as_deref().unwrap_or("backend unavailable");
                    let low = msg.to_ascii_lowercase();
                    let st = if low.contains("not found")
                        || low.contains("cannot find")
                        || low.contains("no such file")
                    {
                        mh_core::contract::ToolStatus::NotInstalled
                    } else if low.contains("unsupported") || low.contains("not a git") {
                        mh_core::contract::ToolStatus::UnsupportedEnv
                    } else {
                        mh_core::contract::ToolStatus::Fail
                    };
                    (st, msg.to_string())
                }
                _ => match ready_item {
                    Some(r) if r.ready == Some(false) => {
                        let st = if matches!(r.state.as_str(), "missing" | "empty") {
                            mh_core::contract::ToolStatus::NotRun
                        } else if r.summary.to_ascii_lowercase().contains("not a git")
                            || r.summary.to_ascii_lowercase().contains("unsupported")
                        {
                            mh_core::contract::ToolStatus::UnsupportedEnv
                        } else {
                            mh_core::contract::ToolStatus::Fail
                        };
                        (st, format!("v{ver} ({tool_count} tools): {}", r.summary))
                    }
                    Some(r) if r.ready == Some(true) => (
                        mh_core::contract::ToolStatus::Pass,
                        format!("v{ver} ({tool_count} tools): {}", r.summary),
                    ),
                    Some(r) => (
                        mh_core::contract::ToolStatus::NotRun,
                        format!("v{ver} ({tool_count} tools): {}", r.summary),
                    ),
                    None => (
                        mh_core::contract::ToolStatus::NotRun,
                        format!("up v{ver} ({tool_count} tools); readiness unknown"),
                    ),
                },
            };
            ledger.push(mh_core::contract::ToolLedgerEntry::new(
                b.name(),
                l_status,
                &l_ev,
            ));
            backends.push(Value::obj(vec![
                ("name", Value::str(b.name())),
                ("ready", ready),
                ("state", Value::str(state)),
                ("up", Value::Bool(status.up)),
                ("starts", Value::int(i64::from(status.starts))),
                ("error", opt(error)),
                ("exited", opt(slot.exited.clone())),
                ("server", server),
                ("tools", Value::int(tool_count as i64)),
                ("disabled", Value::Array(disabled)),
                (
                    "hidden",
                    Value::int(hidden.get(i).copied().unwrap_or(0) as i64),
                ),
                (
                    "ignored_disable",
                    Value::Array(
                        ignored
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
        let ownership = self
            .cfg
            .ownership
            .iter()
            .map(|o| {
                Value::obj(vec![
                    ("feature", Value::str(o.feature.clone())),
                    ("owner", Value::str(o.owner.clone())),
                    ("why", Value::str(o.why.clone())),
                ])
            })
            .collect();
        let jobs: Vec<Value> = self
            .jobs
            .listing()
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
        let gate = self.project.as_deref().map(|proj| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let ctx = mh_hooks::verdict::Ctx {
                project: proj,
                harness: self.data_dir.as_deref(),
                run: &mh_hooks::run_command,
                now,
            };
            mh_hooks::verdict::status_value(&ctx)
        });
        let mut out = Value::obj(vec![
            ("config", Value::str(self.cfg.source.clone())),
            ("tools", listing),
            ("backends", Value::Array(backends)),
            ("read_only_tools", read_only.to_value()),
            ("allow_list", Value::str(read_only.allow_line())),
            ("reviewer_allow_list", Value::str(read_only.reviewer_line())),
            ("seeded_fault_tools", read_only.seeded_value()),
            (
                "jobs",
                Value::obj(vec![
                    ("waiting_on", Value::Array(jobs)),
                    (
                        "note",
                        Value::str("the harness waits on jobs answered early and tells the next hook when each ends"),
                    ),
                ]),
            ),
            ("calls_this_session", self.usage_json()),
            ("seal_feed", lock(&self.seal_stats).to_value()),
            ("failures", self.failures_json()),
            ("ownership", Value::Array(ownership)),
            ("tool_ledger", mh_core::contract::ledger_to_value(&ledger)),
            ("coordinator_non_ic", Value::Bool(self.cfg.brief.coordinator_non_ic)),
            ("native_tools", Value::int(self.native_defs.len() as i64)),
        ]);
        if let Some(g) = gate {
            out.set("gate", g);
        }
        if let Some(line) = read_only.not_listed_line() {
            out.set("read_only_not_listed", Value::str(line));
        }
        out
    }
}

enum BadCall {
    BadTool(String),
    InvalidParams(String),
}

/// A `harness_call`'s own arguments: the tool to run and its arguments
/// (absent or null is `{}`, as for a direct call; non-object `arguments` is
/// rejected with `-32602` invalid params).
fn unwrap_call(args: &Value) -> Result<(String, Value), BadCall> {
    let tool = match args.get("tool") {
        Some(Value::Str(t)) if !t.trim().is_empty() => t.clone(),
        _ => {
            return Err(BadCall::BadTool(
                "give tool as the name of the tool to run".into(),
            ))
        }
    };
    if tool == text::CALL_TOOL {
        return Err(BadCall::BadTool("it cannot call itself".into()));
    }
    let arguments = match args.get("arguments") {
        None | Some(Value::Null) => Value::obj(vec![]),
        Some(a) if a.as_object().is_some() => a.clone(),
        Some(_) => {
            return Err(BadCall::InvalidParams(
                "invalid params: harness_call `arguments` must be a JSON object".into(),
            ))
        }
    };
    Ok((tool, arguments))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[test]
    fn capped_lines() {
        // A 3-byte buffer, so lines span several fill_buf calls.
        let text: &[u8] = b"ab\nabcdefgh\nabcd\n\nxyz";
        let mut r = BufReader::with_capacity(3, text);
        let mut buf = Vec::new();
        let mut got = Vec::new();
        loop {
            match read_line_capped(&mut r, &mut buf, 5).unwrap() {
                Line::Eof => break,
                Line::Read => got.push(String::from_utf8(buf.clone()).unwrap()),
                Line::TooLong => got.push("<too long>".into()),
            }
        }
        assert_eq!(got, ["ab\n", "<too long>", "abcd\n", "\n", "xyz"]);
    }

    /// An over-long line leaves its start in `buf`, so its id can be
    /// answered; the next line reads normally.
    #[test]
    fn too_long_keeps_the_start_for_the_id() {
        let big = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":42,\"params\":\"{}\"}}\n{{\"id\":1}}\n",
            "x".repeat(3 * TOO_LONG_PREFIX)
        );
        let mut r = BufReader::with_capacity(1000, big.as_bytes());
        let mut buf = Vec::new();
        assert!(matches!(
            read_line_capped(&mut r, &mut buf, 2 * TOO_LONG_PREFIX).unwrap(),
            Line::TooLong
        ));
        assert_eq!(buf.len(), TOO_LONG_PREFIX);
        let id = mh_json::find_id(&String::from_utf8_lossy(&buf));
        assert_eq!(id, Some(Value::Num("42".into())));
        assert!(matches!(
            read_line_capped(&mut r, &mut buf, 2 * TOO_LONG_PREFIX).unwrap(),
            Line::Read
        ));
        assert_eq!(buf, b"{\"id\":1}\n");
    }

    fn read_all(text: &[u8], capacity: usize, cap: usize) -> Vec<String> {
        let mut r = BufReader::with_capacity(capacity, text);
        let mut buf = Vec::new();
        let mut got = Vec::new();
        loop {
            match read_line_capped(&mut r, &mut buf, cap).unwrap() {
                Line::Eof => break,
                Line::Read => got.push(String::from_utf8(buf.clone()).unwrap()),
                Line::TooLong => got.push("<too long>".into()),
            }
        }
        got
    }

    /// The cap is on the content: the `\n` or `\r\n` does not count.
    #[test]
    fn cap_excludes_the_terminator() {
        for capacity in [1, 2, 3, 64] {
            let got = read_all(
                b"abcde\nabcdef\nabcde\r\nabcdef\r\nabcd\r\r\nabcde",
                capacity,
                5,
            );
            assert_eq!(
                got,
                [
                    "abcde\n",
                    "<too long>",
                    "abcde\r\n",
                    "<too long>",
                    "abcd\r\r\n",
                    "abcde"
                ],
                "capacity {capacity}"
            );
            assert_eq!(read_all(b"abcdef", capacity, 5), ["<too long>"]);
            assert_eq!(read_all(b"abcdefg\n", capacity, 5), ["<too long>"]);
        }
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        assert_eq!(backoff(1), RETRY_FIRST);
        assert_eq!(backoff(2), RETRY_FIRST * 2);
        assert_eq!(backoff(100), RETRY_MAX);
    }
}
