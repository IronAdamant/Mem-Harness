//! The stdio MCP client: one suite tool's MCP server run as a child
//! process, spoken to with newline-delimited JSON-RPC 2.0 on its stdin and
//! stdout (one message per line).
//!
//! Nothing is spawned until the first `start`, `list_tools` or `call_tool`.
//! A server that exits is restarted on the next use, unless it keeps failing
//! right after starting (see [`Limits::restart_block`]).
//!
//! # Process group
//!
//! On Unix each server is started as the leader of its own process group
//! (unless `keep_children` is set). When its connection ends for any
//! reason (exit, crash, write error, over-long line, shutdown, drop) the
//! whole group is stopped: TERM, up to [`GROUP_GRACE`], then KILL. That
//! also ends whatever a wrapper (`sh -c`, `npx`) started and every process
//! that inherited the server's pipes, which is what lets the reader,
//! stderr and writer threads below finish. A process that left the group
//! (`setsid`) is not reached. Windows has no groups: only the server
//! itself is killed there.
//!
//! # Threads per running server
//!
//! - **start** (only while starting): spawns the process and runs the
//!   handshake. Callers wait for its outcome while watching their cancel
//!   token, so a cancelled call returns at once and the start goes on for
//!   the next caller.
//! - **writer**: owns the child's stdin and writes the messages queued on
//!   a channel. Nobody else touches the pipe, so a server that stops
//!   reading can stall only this thread: callers enqueue and go on
//!   watching their deadline and cancel token. Answers to server requests
//!   (ping) are dropped once [`REPLY_BACKLOG`] bytes wait, and a server
//!   that lets [`MAX_BACKLOG`] bytes pile up is stopped.
//! - **reader**: reads stdout and routes replies to the waiting caller by
//!   id; answers server requests (ping) through the writer queue. It runs
//!   the event sink too, so a slow sink delays later replies (the waiter
//!   below allows for that).
//! - **stderr**: keeps the last stderr lines and echoes them to our stderr
//!   prefixed `[<name>] `.
//! - **waiter**: notices the exit (whether or not stdout reached EOF),
//!   stops the process group, lets the reader finish the last replies and
//!   calls [`Core::end`]. It polls every [`WAIT_POLL_IDLE`] and faster once
//!   woken (stdout EOF, a kill, stdin closed). It also kills a child that
//!   closed stdout (or whose stdin broke) but lingers for more than
//!   [`LINGER`].
//!
//! # Connection states
//!
//! `closed` is set the moment anything shows the connection is unusable
//! (stdout EOF, exit, a write error, an over-long line, shutdown); from then
//! on `ensure` no longer hands it out and starts a fresh process. `ended` is
//! set by `Core::end`, which runs once per connection: it records the reason
//! in the status first and only then fails the waiting calls with that same
//! reason, so a caller's error always matches the status. A call that got
//! the connection just before `closed` was set is failed by `end` too. Each
//! connection carries the number of the start attempt that made it, and the
//! status is written only by the newest attempt, so an old connection that
//! ends late never overwrites a newer one's status.
//!
//! # Lock order
//!
//! `Core::inner` â†’ at most one `Conn` lock. Every `Conn` lock (`pending`,
//! `out`, `child`, `tail`, `linger_from`, `trouble`, `wake`) and
//! `Start::result` is a leaf: it is held only for a short, non-blocking
//! step and never while taking another lock. The one exception is
//! `Conn::group`, held (by itself) while the process group is stopped,
//! which takes at most [`GROUP_GRACE`]. No lock is ever held across a pipe
//! read or write.

use crate::{Backend, BackendEvent, BackendStatus, CallError, CancelToken, EventSink};
use mh_core::config::BASE_ENV;
use mh_core::BackendSpec;
use mh_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The MCP protocol version sent in `initialize`.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// The longest stdout line (one JSON-RPC message) accepted from a server.
/// A longer one ends the connection.
pub const MAX_LINE: usize = 32 << 20;
/// Maximum outbound JSON-RPC line written to a backend stdin by default (`C2-CB-1`).
pub const MAX_OUTBOUND_LINE: usize = 4 << 20;
/// Maximum outbound JSON-RPC line written to `hub` (`coordinationhub` 1 MiB cap, `C2-CB-1`).
pub const MAX_OUTBOUND_LINE_HUB: usize = 1 << 20;
/// How many stderr lines are kept for error messages.
const STDERR_LINES: usize = 20;
/// Each kept (and echoed) stderr line is cut to this many bytes.
const STDERR_LINE_MAX: usize = 4096;
/// An exit this soon after start counts towards the restart-storm guard.
const QUICK_EXIT: Duration = Duration::from_secs(5);
/// This many quick exits (or failed handshakes) in a row block restarts
/// for `restart_block`.
const STORM_EXITS: u32 = 3;
/// How often a waiting call checks its cancel token and deadline.
const POLL: Duration = Duration::from_millis(150);
/// How often the waiter thread checks whether an idle child has exited.
pub const WAIT_POLL_IDLE: Duration = Duration::from_millis(250);
/// How often it checks once something says the end is near.
const WAIT_POLL_FAST: Duration = Duration::from_millis(25);
/// A child that closed stdout (or whose stdin broke) is killed if it is
/// still running this long after.
const LINGER: Duration = Duration::from_secs(2);
/// After the exit, how long to wait for the last stdout and stderr lines
/// when no reply is being read (one being read is waited for until the
/// deadline of the calls waiting for it).
const DRAIN: Duration = Duration::from_secs(1);
/// After TERM, how long the rest of a process group gets before KILL.
pub const GROUP_GRACE: Duration = Duration::from_millis(500);
/// How often the group is checked during that grace.
const GROUP_POLL: Duration = Duration::from_millis(20);
/// The most `tools/list` pages followed before giving up.
const MAX_PAGES: usize = 1000;
/// The reader's line buffer is freed after a line longer than this.
const READ_BUF_KEEP: usize = 1 << 20;
/// Answers to server requests (ping) are dropped while this many bytes
/// wait to be written: a server that does not read gets no more queued.
pub const REPLY_BACKLOG: usize = 1 << 20;
/// A server that leaves this many bytes unwritten in its queue is stopped.
pub const MAX_BACKLOG: usize = 32 << 20;

/// Time limits. The defaults suit the suite tools; [`StdioBackend::new`]
/// takes `handshake`, `page` and `call` from the spec, and tests shorten
/// them with [`StdioBackend::with_limits`].
#[derive(Clone, Debug)]
pub struct Limits {
    /// Wait for the `initialize` reply.
    pub handshake: Duration,
    /// Wait for each `tools/list` page.
    pub page: Duration,
    /// Overall cap on one `tools/call` (some suite calls block for minutes).
    /// Counted from when the request is sent: a call that has to start the
    /// server first also waits for the start (bounded by `handshake`).
    pub call: Duration,
    /// After [`STORM_EXITS`] failed starts or exits in a row, each within
    /// 5 s of starting, refuse to restart for this long.
    pub restart_block: Duration,
    /// On shutdown, how long to wait after closing stdin before killing.
    pub shutdown_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            handshake: Duration::from_secs(20),
            page: Duration::from_secs(20),
            call: Duration::from_secs(3600),
            restart_block: Duration::from_secs(30),
            shutdown_grace: Duration::from_secs(2),
        }
    }
}

impl Limits {
    /// The defaults, with the spec's `handshake_s` (handshake and each
    /// `tools/list` page) and `call_s`.
    pub fn from_spec(spec: &BackendSpec) -> Limits {
        Limits {
            handshake: Duration::from_secs(spec.handshake_s),
            page: Duration::from_secs(spec.handshake_s),
            call: Duration::from_secs(spec.call_s),
            ..Limits::default()
        }
    }
}

type Reply = Result<Value, CallError>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `Condvar::wait_timeout`, ignoring poison like [`lock`].
fn wait_on<'a, T>(cv: &Condvar, g: MutexGuard<'a, T>, d: Duration) -> MutexGuard<'a, T> {
    match cv.wait_timeout(g, d) {
        Ok((g, _)) => g,
        Err(e) => e.into_inner().0,
    }
}

/// One call waiting for its reply.
struct Waiting {
    tx: Sender<Reply>,
    /// When the caller gives up.
    until: Instant,
}

/// Calls waiting for a reply, and why the connection ended (once it has).
#[derive(Default)]
struct Pending {
    dead: Option<String>,
    waiting: HashMap<u64, Waiting>,
}

/// One running server process.
struct Conn {
    /// `command args...` as configured, for messages.
    label: String,
    /// The start attempt that made it (see the module docs).
    seq: u64,
    /// Its process group (its own pid), when it leads one (Unix).
    pgid: Option<u32>,
    /// The job holding it and everything it starts (Windows): the stand-in
    /// for the process group. Closing it ends whatever is left in it.
    job: Option<mh_sys::Job>,
    /// The writer thread's queue; `None` once stdin is being closed.
    /// `Sender::send` never blocks, so this is held only for a push.
    out: Mutex<Option<Sender<Vec<u8>>>>,
    /// Bytes queued and not yet written.
    queued: AtomicUsize,
    /// The length of the line the writer is writing now (part of `queued`).
    writing: AtomicUsize,
    child: Mutex<Child>,
    pending: Mutex<Pending>,
    tail: Mutex<VecDeque<String>>,
    stdout_done: AtomicBool,
    stderr_done: AtomicBool,
    /// The reader holds part of a line, or lines it has not handled yet.
    stdout_busy: AtomicBool,
    started: Instant,
    /// The handshake finished.
    ready: AtomicBool,
    /// Unusable: no new calls are routed here (see the module docs).
    closed: AtomicBool,
    /// When stdout closed or stdin broke; the waiter kills the child if it
    /// is still running `LINGER` after this.
    linger_from: Mutex<Option<Instant>>,
    /// We killed it.
    killed: AtomicBool,
    /// What went wrong besides the exit itself (write error, over-long
    /// line); the first one is put in the exit reason.
    trouble: Mutex<Option<String>>,
    /// We are stopping it on purpose (shutdown): no storm count, no event.
    closing: AtomicBool,
    /// `end` has run.
    ended: AtomicBool,
    /// Set (with `wake_cv`) to make the waiter look now and poll faster.
    wake: Mutex<bool>,
    wake_cv: Condvar,
    /// The process group has been stopped.
    group: Mutex<bool>,
    /// Live Unix descendants captured before signalling the leader/group so
    /// detached-pgid grandchildren (e.g. `bilanx-mcp` subprocesses) are also
    /// terminated cleanly on `stdin_eof` or `SIGTERM`.
    extra_descendants: Mutex<Vec<u32>>,
}

impl Conn {
    /// Queue one already-serialized JSON-RPC line (ending in `\n`) for the writer
    /// thread. Never blocks; stops a server whose stdin backlog exceeds [`MAX_BACKLOG`].
    fn send_bytes(&self, line: Vec<u8>) {
        // The line the writer is in the middle of is not backlog: one big
        // call to a busy server is waiting to be read, not piling up.
        let before = self
            .queued
            .load(Ordering::SeqCst)
            .saturating_sub(self.writing.load(Ordering::SeqCst));
        if before > MAX_BACKLOG {
            self.note_trouble(format!(
                "stopped reading its stdin ({} MiB waiting to be written)",
                before >> 20
            ));
            self.closed.store(true, Ordering::SeqCst);
            self.kill();
            return;
        }
        self.push_bytes(line);
    }

    /// Queue one message as one line for the writer thread. Never blocks.
    /// A message queued after stdin closed is dropped: the connection is
    /// ending, and `end` fails whoever waits for a reply. A server that
    /// has left more than [`MAX_BACKLOG`] bytes unread is stopped.
    fn send(&self, msg: &Value) {
        let mut line = msg.to_json().into_bytes();
        line.push(b'\n');
        self.send_bytes(line);
    }

    /// Queue an answer to a server request, unless the server is not
    /// reading: then it is dropped (the server has not read the earlier
    /// ones either).
    fn send_reply(&self, msg: &Value) {
        let waiting = self
            .queued
            .load(Ordering::SeqCst)
            .saturating_sub(self.writing.load(Ordering::SeqCst));
        if waiting > REPLY_BACKLOG {
            return;
        }
        let mut line = msg.to_json().into_bytes();
        line.push(b'\n');
        self.push_bytes(line);
    }

    fn push_bytes(&self, line: Vec<u8>) {
        let n = line.len();
        let sent = match lock(&self.out).as_ref() {
            Some(tx) => {
                self.queued.fetch_add(n, Ordering::SeqCst);
                tx.send(line).is_ok()
            }
            None => true,
        };
        if !sent {
            self.queued.fetch_sub(n, Ordering::SeqCst);
        }
    }

    /// Stop writing: the writer thread drops stdin once it is past any
    /// write in progress (which a kill ends).
    fn close_stdin(&self) {
        self.closed.store(true, Ordering::SeqCst);
        *lock(&self.out) = None;
        self.wake();
    }

    fn note_trouble(&self, what: String) {
        lock(&self.trouble).get_or_insert(what);
    }

    /// Tell the waiter to look now.
    fn wake(&self) {
        *lock(&self.wake) = true;
        self.wake_cv.notify_all();
    }

    /// Mark unusable and let the waiter kill it if it does not exit soon.
    fn linger(&self) {
        self.closed.store(true, Ordering::SeqCst);
        lock(&self.linger_from).get_or_insert_with(Instant::now);
        self.wake();
    }

    /// Snapshot live Unix descendants of `pid` while `pgid` is active
    /// (i.e. `keep_children` is false) and remember them for `stop_group`.
    fn snapshot_descendants(&self, pid: u32) -> Vec<u32> {
        if self.pgid.is_none() {
            return Vec::new();
        }
        let desc = mh_sys::ProcessTable::read().descendants(pid);
        if !desc.is_empty() {
            let mut saved = lock(&self.extra_descendants);
            for &d in &desc {
                if !saved.contains(&d) {
                    saved.push(d);
                }
            }
        }
        desc
    }

    /// Snapshot descendants while the child process is still alive (called
    /// before closing stdin on shutdown so detached-pgid grandchildren are
    /// captured even if the child exits immediately on stdin EOF).
    pub(super) fn snapshot_live_descendants(&self) {
        if self.pgid.is_none() {
            return;
        }
        let pid = {
            let mut child = lock(&self.child);
            match child.try_wait() {
                Ok(None) => Some(child.id()),
                _ => None,
            }
        };
        if let Some(pid) = pid {
            let _ = self.snapshot_descendants(pid);
        }
    }

    /// Kill the child unless it has already exited, and send the rest of
    /// its group (plus any detached-pgid descendants) TERM (the waiter finishes
    /// stopping the group). Does not wait.
    fn kill(&self) {
        {
            let mut child = lock(&self.child);
            if let Ok(None) = child.try_wait() {
                self.killed.store(true, Ordering::SeqCst);
                let desc = self.snapshot_descendants(child.id());
                // Not reaped yet, so its pid still names the group.
                if let Some(g) = self.pgid {
                    mh_sys::signal_group(g, mh_sys::SIGTERM);
                }
                for &pid in &desc {
                    mh_sys::signal(pid, mh_sys::SIGTERM);
                }
                // Windows has no TERM: end the whole job now.
                if let Some(j) = &self.job {
                    j.terminate();
                }
                let _ = child.kill();
            }
        }
        self.wake();
    }

    /// Stop what is left of the process group and any captured detached-pgid
    /// descendants: TERM, up to [`GROUP_GRACE`], then KILL. Runs once (a second
    /// caller waits for the first). Called once the leader is reaped: its pid
    /// stays reserved as the group id for as long as any member lives, and the
    /// wait stops at the first check that finds the group and descendants empty,
    /// so a KILL is never sent to an id that has been given to someone else.
    fn stop_group(&self) {
        if let Some(j) = &self.job {
            j.terminate();
        }
        let Some(pgid) = self.pgid else {
            return;
        };
        let mut done = lock(&self.group);
        if std::mem::replace(&mut *done, true) {
            return;
        }
        let extra = lock(&self.extra_descendants).clone();
        let mut group_alive = mh_sys::signal_group(pgid, mh_sys::SIGTERM);
        let mut live_extra: Vec<u32> = extra
            .into_iter()
            .filter(|&pid| mh_sys::signal(pid, mh_sys::SIGTERM))
            .collect();
        if !group_alive && live_extra.is_empty() {
            return;
        }
        let until = Instant::now() + GROUP_GRACE;
        while Instant::now() < until {
            thread::sleep(GROUP_POLL);
            if group_alive {
                group_alive = mh_sys::signal_group(pgid, 0);
            }
            live_extra.retain(|&pid| mh_sys::alive(pid));
            if !group_alive && live_extra.is_empty() {
                return;
            }
        }
        if group_alive {
            mh_sys::signal_group(pgid, mh_sys::SIGKILL);
        }
        for pid in live_extra {
            if mh_sys::alive(pid) {
                mh_sys::signal(pid, mh_sys::SIGKILL);
            }
        }
    }

    /// `; last stderr lines:\n  ...` or `; no stderr output`.
    fn tail_text(&self) -> String {
        let tail = lock(&self.tail);
        if tail.is_empty() {
            "; no stderr output".to_string()
        } else {
            let lines: Vec<&str> = tail.iter().map(String::as_str).collect();
            format!("; last stderr lines:\n  {}", lines.join("\n  "))
        }
    }

    /// Wait up to `grace` for the process to exit, then kill it (with its
    /// group and captured detached descendants, while the leader is not yet
    /// reaped). Holds the child lock only for each `try_wait` (and the kill).
    fn reap(&self, grace: Duration) -> String {
        self.snapshot_live_descendants();
        let deadline = Instant::now() + grace;
        loop {
            {
                let mut child = lock(&self.child);
                match child.try_wait() {
                    Ok(Some(st)) => return st.to_string(),
                    Ok(None) if Instant::now() >= deadline => {
                        self.killed.store(true, Ordering::SeqCst);
                        let desc = self.snapshot_descendants(child.id());
                        if let Some(g) = self.pgid {
                            mh_sys::signal_group(g, mh_sys::SIGKILL);
                        }
                        for &pid in &desc {
                            mh_sys::signal(pid, mh_sys::SIGKILL);
                        }
                        if let Some(j) = &self.job {
                            j.terminate();
                        }
                        let _ = child.kill();
                        return match child.wait() {
                            Ok(st) => format!("{st}, killed"),
                            Err(e) => format!("killed; wait failed: {e}"),
                        };
                    }
                    Ok(None) => {}
                    Err(e) => return format!("exit status unknown: {e}"),
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn live(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
            && !self.closed.load(Ordering::SeqCst)
            && !self.ended.load(Ordering::SeqCst)
    }

    /// The latest deadline among the calls waiting for a reply.
    fn last_deadline(&self) -> Option<Instant> {
        lock(&self.pending).waiting.values().map(|w| w.until).max()
    }
}

mod core;
mod loops;
mod spawn;

use core::{Core, Inner, Start};
use loops::{clip, notification, reader_loop, stderr_loop, waiter_loop, writer_loop};
pub use spawn::StdioBackend;
