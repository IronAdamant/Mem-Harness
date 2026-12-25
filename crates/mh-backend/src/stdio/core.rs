use super::*;

/// One start in progress: its callers wait here for the outcome.
#[derive(Default)]
pub(super) struct Start {
    result: Mutex<Option<Result<Arc<Conn>, CallError>>>,
    cv: Condvar,
}

impl Start {
    pub(super) fn finish(&self, r: Result<Arc<Conn>, CallError>) {
        *lock(&self.result) = Some(r);
        self.cv.notify_all();
    }

    /// Wait for the outcome, or until `cancel` fires.
    pub(super) fn wait(&self, cancel: Option<&CancelToken>) -> Result<Arc<Conn>, CallError> {
        let mut g = lock(&self.result);
        loop {
            if let Some(r) = g.as_ref() {
                return r.clone();
            }
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(CallError::Cancelled);
            }
            g = wait_on(&self.cv, g, POLL);
        }
    }
}

pub(super) struct Inner {
    pub(super) conn: Option<Arc<Conn>>,
    pub(super) status: BackendStatus,
    /// Failed starts and exits in a row that came within `QUICK_EXIT` of
    /// their start.
    pub(super) quick_exits: u32,
    /// When the storm guard tripped.
    pub(super) blocked_at: Option<Instant>,
    /// Start attempts so far; a connection's `seq` is the attempt that made it.
    pub(super) attempts: u64,
    /// The attempt whose outcome the status shows.
    pub(super) status_seq: u64,
    /// The start in progress, if any.
    pub(super) starting: Option<Arc<Start>>,
    /// Bumped by shutdown: a start begun before it neither spawns nor goes
    /// live after it.
    pub(super) epoch: u64,
}

/// State shared with the connection threads.
pub(super) struct Core {
    pub(super) name: String,
    pub(super) sink: EventSink,
    pub(super) next_id: AtomicU64,
    pub(super) inner: Mutex<Inner>,
}

impl Core {
    /// Send a request and wait for its reply. Never blocks on the pipe: the
    /// waiter is registered before serialization (so eager replies cannot race
    /// `to_json()`), the serialized line is capped at `max_outbound_line`
    /// before writing (`C2-CB-1`), and deadline/cancel are checked every `POLL`.
    pub(super) fn request(
        &self,
        conn: &Conn,
        method: &str,
        params: Value,
        limit: Duration,
        max_outbound_line: usize,
        cancel: Option<&CancelToken>,
    ) -> Reply {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        let deadline = Instant::now() + limit;
        {
            // `end` sets `dead` and drains `waiting` under this lock, so
            // either we see `dead` here or `end` fails our entry.
            let mut p = lock(&conn.pending);
            if let Some(why) = &p.dead {
                return Err(CallError::Unavailable(why.clone()));
            }
            p.waiting.insert(
                id,
                Waiting {
                    tx,
                    until: deadline,
                },
            );
        }
        let wire = Value::obj(vec![
            ("jsonrpc", Value::str("2.0")),
            ("id", Value::int(id as i64)),
            ("method", Value::str(method)),
            ("params", params),
        ]);
        let mut line = wire.to_json().into_bytes();
        line.push(b'\n');
        if line.len() > max_outbound_line {
            lock(&conn.pending).waiting.remove(&id);
            return Err(CallError::Rpc {
                code: -32600,
                message: format!(
                    "{}: request exceeds maximum outbound line size ({} > {} bytes)",
                    self.name,
                    line.len(),
                    max_outbound_line
                ),
                data: None,
            });
        }
        conn.send_bytes(line);
        loop {
            let wait = POLL.min(deadline.saturating_duration_since(Instant::now()));
            match rx.recv_timeout(wait) {
                Ok(reply) => return reply,
                Err(RecvTimeoutError::Disconnected) => {
                    let why = lock(&conn.pending).dead.clone();
                    return Err(CallError::Unavailable(
                        why.unwrap_or_else(|| format!("{}: connection closed", self.name)),
                    ));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if cancel.is_some_and(CancelToken::is_cancelled) {
                        self.abandon(conn, id, method, "cancelled by client");
                        return Err(CallError::Cancelled);
                    }
                    if Instant::now() >= deadline {
                        self.abandon(conn, id, method, "timed out");
                        return Err(CallError::Timeout(format!(
                            "{}: no reply to {method} within {} s",
                            self.name,
                            limit.as_secs_f64()
                        )));
                    }
                }
            }
        }
    }

    /// Stop waiting for `id` and tell the server (queued, never blocks).
    /// `initialize` is never cancelled (MCP forbids it); a start that gives
    /// up on it ends the connection instead.
    pub(super) fn abandon(&self, conn: &Conn, id: u64, method: &str, reason: &str) {
        lock(&conn.pending).waiting.remove(&id);
        if method == "initialize" {
            return;
        }
        conn.send(&notification(
            "notifications/cancelled",
            Value::obj(vec![
                ("requestId", Value::int(id as i64)),
                ("reason", Value::str(reason)),
            ]),
        ));
    }

    /// Route one message from the server. Runs on the reader thread; any
    /// answer goes through the writer queue, so it never blocks (the sink
    /// may).
    pub(super) fn handle(&self, conn: &Conn, mut msg: Value) {
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        let id = msg.get("id").filter(|v| !v.is_null()).cloned();
        match (method, id) {
            (Some(method), Some(id)) => {
                let reply = if method == "ping" {
                    Value::obj(vec![
                        ("jsonrpc", Value::str("2.0")),
                        ("id", id),
                        ("result", Value::obj(vec![])),
                    ])
                } else {
                    Value::obj(vec![
                        ("jsonrpc", Value::str("2.0")),
                        ("id", id),
                        (
                            "error",
                            Value::obj(vec![
                                ("code", Value::int(-32601)),
                                ("message", Value::str(format!("method not found: {method}"))),
                            ]),
                        ),
                    ])
                };
                conn.send_reply(&reply);
            }
            (Some(method), None) => match method.as_str() {
                "notifications/tools/list_changed" => {
                    (self.sink)(&self.name, BackendEvent::ToolsChanged)
                }
                "notifications/progress" | "notifications/message" => {
                    (self.sink)(&self.name, BackendEvent::Relay(msg))
                }
                _ => {}
            },
            (None, Some(id)) => {
                let reply = if let Some(err) = msg.get("error") {
                    Err(CallError::Rpc {
                        code: err.get("code").and_then(Value::as_i64).unwrap_or(-32603),
                        message: err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        data: err.get("data").cloned(),
                    })
                } else if let Some(result) = msg.remove("result") {
                    Ok(result)
                } else {
                    eprintln!(
                        "[{}] skipping a reply with neither result nor error: {}",
                        self.name,
                        clip(&msg.to_json())
                    );
                    return;
                };
                // A reply for a call we gave up on (cancelled, timed out) is dropped.
                let waiter = id
                    .as_i64()
                    .and_then(|n| u64::try_from(n).ok())
                    .and_then(|n| lock(&conn.pending).waiting.remove(&n));
                if let Some(w) = waiter {
                    let _ = w.tx.send(reply);
                }
            }
            (None, None) => {
                // C2-CB-1: if a backend returns a JSON-RPC error with `id: null`
                // while request(s) are pending (e.g. oversized line rejection),
                // fail the pending waiter(s) cleanly instead of hanging forever.
                if let Some(err) = msg.get("error") {
                    let waiters: Vec<Sender<Reply>> = {
                        let mut p = lock(&conn.pending);
                        p.waiting.drain().map(|(_, w)| w.tx).collect()
                    };
                    if !waiters.is_empty() {
                        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32600);
                        let message = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("backend returned JSON-RPC error with null id")
                            .to_string();
                        let data = err.get("data").cloned();
                        for tx in waiters {
                            let _ = tx.send(Err(CallError::Rpc {
                                code,
                                message: message.clone(),
                                data: data.clone(),
                            }));
                        }
                        return;
                    }
                }
                eprintln!(
                    "[{}] skipping a message with no method and no id: {}",
                    self.name,
                    clip(&msg.to_json())
                );
            }
        }
    }

    /// The connection is over: stop it, update the status and the storm
    /// guard, then fail every waiting call with `reason` and report the
    /// exit. Runs once per connection; takes no lock while holding another
    /// and never waits on the process or its pipes.
    pub(super) fn end(&self, conn: &Arc<Conn>, reason: String) {
        conn.closed.store(true, Ordering::SeqCst);
        if conn.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        // New calls fail from here on. Waiting calls are failed only after
        // the status says why, so a caller that sees the error and then
        // reads the status finds the same reason there.
        let waiting: Vec<_> = {
            let mut p = lock(&conn.pending);
            p.dead = Some(reason.clone());
            p.waiting.drain().map(|(_, w)| w.tx).collect()
        };
        conn.close_stdin();
        // The waiter thread reaps it and stops its group.
        conn.kill();
        let closing = conn.closing.load(Ordering::SeqCst);
        {
            let mut inner = lock(&self.inner);
            if inner.conn.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
                inner.conn = None;
                inner.status.up = false;
            }
            if !closing {
                // An old connection ending late must not overwrite the
                // status of a newer start.
                if conn.seq >= inner.status_seq {
                    inner.status.error = Some(reason.clone());
                    inner.status_seq = conn.seq;
                }
                // A start that never finished its handshake counts however
                // long it took (a server that hangs at startup).
                if !conn.ready.load(Ordering::SeqCst) || conn.started.elapsed() < QUICK_EXIT {
                    inner.quick_exits += 1;
                    if inner.quick_exits >= STORM_EXITS {
                        inner.blocked_at = Some(Instant::now());
                    }
                } else {
                    inner.quick_exits = 0;
                }
            }
        }
        for tx in waiting {
            let _ = tx.send(Err(CallError::Unavailable(reason.clone())));
        }
        if !closing && conn.ready.load(Ordering::SeqCst) {
            (self.sink)(&self.name, BackendEvent::Exited(reason));
        }
    }
}
