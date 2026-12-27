use super::*;

/// How to start the server, and the time limits.
#[derive(Clone)]
pub(super) struct Launch {
    command: String,
    args: Vec<String>,
    /// `spec.env`, applied before `env`.
    spec_env: Vec<(String, String)>,
    env: Vec<(String, String)>,
    /// `spec.env_pass`: when set, the child's environment starts empty.
    env_pass: Option<Vec<String>>,
    /// `spec.keep_children`: no process group of its own.
    keep_children: bool,
    project: PathBuf,
    limits: Limits,
    max_outbound_line: usize,
}

impl Launch {
    fn label(&self) -> String {
        std::iter::once(self.command.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// One start attempt of `core`'s server: spawn it, then the handshake.
    /// Runs on the start thread; `epoch` is the shutdown count when the
    /// start was asked for.
    fn start(&self, core: &Arc<Core>, epoch: u64) -> Result<Arc<Conn>, CallError> {
        let conn = {
            let mut inner = lock(&core.inner);
            if inner.epoch != epoch {
                return Err(CallError::Unavailable(format!("{}: shut down", core.name)));
            }
            inner.attempts += 1;
            let seq = inner.attempts;
            match self.spawn(core, seq) {
                Ok(conn) => {
                    inner.status.starts += 1;
                    inner.conn = Some(conn.clone());
                    conn
                }
                Err(why) => {
                    inner.status.error = Some(why.clone());
                    inner.status_seq = seq;
                    return Err(CallError::Unavailable(why));
                }
            }
        };
        match self.handshake(core, &conn) {
            Ok((server_info, instructions)) => {
                let mut inner = lock(&core.inner);
                if conn.ended.load(Ordering::SeqCst) {
                    let why = lock(&conn.pending).dead.clone().unwrap_or_default();
                    return Err(CallError::Unavailable(why));
                }
                if inner.epoch != epoch {
                    // Shutdown took it and is stopping it.
                    return Err(CallError::Unavailable(format!("{}: shut down", core.name)));
                }
                // If it is already `closed` (exited right after the
                // handshake), calls on it wait for `end` and get its reason.
                conn.ready.store(true, Ordering::SeqCst);
                inner.status.up = true;
                inner.status.server_info = server_info;
                inner.status.instructions = instructions;
                inner.status_seq = inner.status_seq.max(conn.seq);
                Ok(conn)
            }
            Err(e) => {
                let why = match e {
                    CallError::Unavailable(s) => s,
                    other => format!(
                        "{}: initialize failed: {other}{}",
                        core.name,
                        conn.tail_text()
                    ),
                };
                core.end(&conn, why);
                // `end` is once-only; report what it recorded.
                let why = lock(&conn.pending).dead.clone().unwrap_or_default();
                Err(CallError::Unavailable(why))
            }
        }
    }

    /// Start the process and its four threads. The caller holds the state
    /// lock.
    pub(super) fn spawn(&self, core: &Arc<Core>, seq: u64) -> Result<Arc<Conn>, String> {
        let name = &core.name;
        let path = mh_core::project::find_command(&self.command, &self.project).ok_or_else(|| {
            format!(
                "{name}: cannot find `{}` on PATH or ~/.cargo/bin; install it or set `command` in harness.json",
                self.command
            )
        })?;
        // Defense-in-depth (`C2-RT-13`): never spawn an untrusted `.cmd`/`.bat`/symlink
        // shim for a bare IronAdamant suite sibling binary.
        if mh_core::project::is_suite_sibling_command(&self.command)
            && !mh_core::project::is_trusted_suite_binary(&path)
        {
            return Err(format!(
                "{name}: refusing untrusted suite sibling binary `{}`",
                path.display()
            ));
        }
        let mut cmd = Command::new(&path);
        mh_core::git_exec::scrub_git_env(&mut cmd);
        cmd.args(&self.args);
        if let Some(pass) = &self.env_pass {
            cmd.env_clear();
            for k in BASE_ENV
                .iter()
                .copied()
                .chain(pass.iter().map(String::as_str))
            {
                if let Some(v) = std::env::var_os(k) {
                    cmd.env(k, v);
                }
            }
        }
        let grouped = !self.keep_children;
        #[cfg(unix)]
        if grouped {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .envs(self.spec_env.iter().map(|(k, v)| (k, v)))
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&self.project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "{name}: cannot start `{}` in {}: {e}",
                    path.display(),
                    self.project.display()
                )
            })?;
        // Windows: put the child in a job at once, so the processes it
        // starts join it too (one started in the moment before this does
        // not). Without a job only the child itself can be stopped.
        let job = if grouped && cfg!(windows) {
            mh_sys::Job::new(true).filter(|j| j.assign(&child))
        } else {
            None
        };
        let stdin = child.stdin.take().ok_or("stdin was not piped")?;
        let stdout = child.stdout.take().ok_or("stdout was not piped")?;
        let stderr = child.stderr.take().ok_or("stderr was not piped")?;
        let (tx, rx) = mpsc::channel();
        let conn = Arc::new(Conn {
            label: self.label(),
            seq,
            pgid: (grouped && cfg!(unix)).then(|| child.id()),
            job,
            out: Mutex::new(Some(tx)),
            queued: AtomicUsize::new(0),
            writing: AtomicUsize::new(0),
            child: Mutex::new(child),
            pending: Mutex::new(Pending::default()),
            tail: Mutex::new(VecDeque::with_capacity(STDERR_LINES)),
            stdout_done: AtomicBool::new(false),
            stderr_done: AtomicBool::new(false),
            stdout_busy: AtomicBool::new(false),
            started: Instant::now(),
            ready: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            linger_from: Mutex::new(None),
            killed: AtomicBool::new(false),
            trouble: Mutex::new(None),
            closing: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            wake: Mutex::new(false),
            wake_cv: Condvar::new(),
            group: Mutex::new(false),
            extra_descendants: Mutex::new(Vec::new()),
        });
        let thread = |role: &str| thread::Builder::new().name(format!("mh-{name}-{role}"));
        let c = conn.clone();
        let writer = thread("stdin").spawn(move || writer_loop(c, stdin, rx));
        let (n, c) = (name.clone(), conn.clone());
        let errs = thread("stderr").spawn(move || stderr_loop(n, c, stderr));
        let (core2, c) = (core.clone(), conn.clone());
        let reader = thread("stdout").spawn(move || reader_loop(core2, c, stdout));
        // The waiter goes last: it is the one that calls `end`, and the
        // caller holds the state lock, so if any thread failed to start the
        // connection is torn down here without `Core::end`.
        let started = writer.and(errs).and(reader).and_then(|_| {
            let (core, c) = (core.clone(), conn.clone());
            thread("wait").spawn(move || waiter_loop(core, c))
        });
        if let Err(e) = started {
            conn.closing.store(true, Ordering::SeqCst);
            conn.ended.store(true, Ordering::SeqCst);
            conn.close_stdin();
            conn.reap(Duration::ZERO);
            conn.stop_group();
            return Err(format!("{name}: cannot start a connection thread: {e}"));
        }
        Ok(conn)
    }

    /// `initialize`, then `notifications/initialized`.
    fn handshake(
        &self,
        core: &Core,
        conn: &Conn,
    ) -> Result<(Option<Value>, Option<String>), CallError> {
        let params = Value::obj(vec![
            ("protocolVersion", Value::str(PROTOCOL_VERSION)),
            ("capabilities", Value::obj(vec![])),
            (
                "clientInfo",
                Value::obj(vec![
                    ("name", Value::str("mem-harness")),
                    ("version", Value::str(env!("CARGO_PKG_VERSION"))),
                ]),
            ),
        ]);
        let result = core.request(
            conn,
            "initialize",
            params,
            self.limits.handshake,
            self.max_outbound_line,
            None,
        )?;
        conn.send(&notification(
            "notifications/initialized",
            Value::obj(vec![]),
        ));
        let server_info = result.get("serverInfo").cloned();
        let instructions = result
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok((server_info, instructions))
    }
}

/// An MCP client for one stdio MCP server.
pub struct StdioBackend {
    core: Arc<Core>,
    launch: Arc<Launch>,
}

impl StdioBackend {
    /// `env` is the extra environment for the process (normally
    /// `Config::backend_env`: `spec.env` plus the computed disable variable),
    /// applied after `spec.env`. With `spec.env_pass` set, the child gets
    /// only [`BASE_ENV`] and the listed variables from our environment, then
    /// `spec.env` and `env`; otherwise it inherits ours. Time limits come
    /// from `spec.handshake_s` and `spec.call_s` (see [`Limits::from_spec`]).
    /// Spawns nothing.
    pub fn new(
        spec: &BackendSpec,
        env: Vec<(String, String)>,
        project: &Path,
        sink: EventSink,
    ) -> StdioBackend {
        StdioBackend {
            core: Arc::new(Core {
                name: spec.name.clone(),
                sink,
                next_id: AtomicU64::new(1),
                inner: Mutex::new(Inner {
                    conn: None,
                    status: BackendStatus::default(),
                    quick_exits: 0,
                    blocked_at: None,
                    attempts: 0,
                    status_seq: 0,
                    starting: None,
                    epoch: 0,
                }),
            }),
            launch: Arc::new(Launch {
                command: spec.command.clone(),
                args: spec.args.clone(),
                spec_env: spec.env.clone(),
                env,
                env_pass: spec.env_pass.clone(),
                keep_children: spec.keep_children,
                project: project.to_path_buf(),
                limits: Limits::from_spec(spec),
                max_outbound_line: if spec.name.eq_ignore_ascii_case("hub") {
                    MAX_OUTBOUND_LINE_HUB
                } else {
                    MAX_OUTBOUND_LINE
                },
            }),
        }
    }

    /// Replace the time limits (tests use short ones). Applies to starts
    /// begun after it.
    pub fn with_limits(mut self, limits: Limits) -> StdioBackend {
        Arc::make_mut(&mut self.launch).limits = limits;
        self
    }

    /// Override the outbound JSON-RPC line byte cap (for backlog stress tests).
    pub fn with_max_outbound_line(mut self, max_outbound_line: usize) -> StdioBackend {
        Arc::make_mut(&mut self.launch).max_outbound_line = max_outbound_line;
        self
    }

    /// The running, initialized connection; starts the server if needed.
    /// Only one start runs at a time and every caller waits for the same
    /// outcome; a caller whose `cancel` fires stops waiting (the start goes
    /// on).
    fn ensure(&self, cancel: Option<&CancelToken>) -> Result<Arc<Conn>, CallError> {
        let start = {
            let mut inner = lock(&self.core.inner);
            if let Some(c) = inner.conn.as_ref().filter(|c| c.live()) {
                return Ok(c.clone());
            }
            match &inner.starting {
                Some(s) => s.clone(),
                None => {
                    if let Some(at) = inner.blocked_at {
                        let until = at + self.launch.limits.restart_block;
                        let now = Instant::now();
                        if now < until {
                            let last = inner.status.error.clone().unwrap_or_default();
                            return Err(CallError::Unavailable(format!(
                                "{}: failed {STORM_EXITS} times in a row within {} s of starting (or never finished starting); not restarting for another {} s. Fix the cause and retry. Last error: {last}",
                                self.core.name,
                                QUICK_EXIT.as_secs(),
                                (until - now).as_secs() + 1,
                            )));
                        }
                        inner.blocked_at = None;
                    }
                    let s = Arc::new(Start::default());
                    let (core, launch, s2) = (self.core.clone(), self.launch.clone(), s.clone());
                    let epoch = inner.epoch;
                    thread::Builder::new()
                        .name(format!("mh-{}-start", self.core.name))
                        .spawn(move || {
                            // Callers wait for `finish`, so it must run
                            // even if the start panics.
                            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                launch.start(&core, epoch)
                            }))
                            .unwrap_or_else(|_| {
                                Err(CallError::Unavailable(format!(
                                    "{}: the start failed unexpectedly",
                                    core.name
                                )))
                            });
                            {
                                let mut inner = lock(&core.inner);
                                if inner.starting.as_ref().is_some_and(|s| Arc::ptr_eq(s, &s2)) {
                                    inner.starting = None;
                                }
                            }
                            s2.finish(r);
                        })
                        .map_err(|e| {
                            CallError::Unavailable(format!(
                                "{}: cannot start a thread: {e}",
                                self.core.name
                            ))
                        })?;
                    // The start thread waits for this lock before it
                    // touches `starting`.
                    inner.starting = Some(s.clone());
                    s
                }
            }
        };
        start.wait(cancel)
    }
}

impl Backend for StdioBackend {
    fn name(&self) -> &str {
        &self.core.name
    }

    fn start(&self) -> Result<(), CallError> {
        self.ensure(None).map(|_| ())
    }

    fn status(&self) -> BackendStatus {
        let inner = lock(&self.core.inner);
        let mut st = inner.status.clone();
        st.up = inner.conn.as_ref().is_some_and(|c| c.live());
        st
    }

    fn list_tools(&self) -> Result<Vec<Value>, CallError> {
        let conn = self.ensure(None)?;
        let page_limit = self.launch.limits.page;
        let mut tools = Vec::new();
        let mut cursor: Option<Value> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(c) => Value::obj(vec![("cursor", c.clone())]),
                None => Value::obj(vec![]),
            };
            let page = self.core.request(
                &conn,
                "tools/list",
                params,
                page_limit,
                self.launch.max_outbound_line,
                None,
            )?;
            match page.get("tools") {
                Some(Value::Array(items)) => tools.extend(items.iter().cloned()),
                None => {}
                Some(_) => {
                    return Err(CallError::Unavailable(format!(
                        "{}: tools/list reply has a `tools` that is not a list",
                        self.core.name
                    )))
                }
            }
            match page.get("nextCursor") {
                None | Some(Value::Null) => return Ok(tools),
                Some(Value::Str(s)) if s.is_empty() => return Ok(tools),
                Some(next) => {
                    if cursor.as_ref() == Some(next) {
                        return Err(CallError::Unavailable(format!(
                            "{}: tools/list returned the same nextCursor {next} twice",
                            self.core.name
                        )));
                    }
                    cursor = Some(next.clone());
                }
            }
        }
        Err(CallError::Unavailable(format!(
            "{}: tools/list has more than {MAX_PAGES} pages",
            self.core.name
        )))
    }

    fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        meta: Option<Value>,
        cancel: &CancelToken,
    ) -> Result<Value, CallError> {
        if cancel.is_cancelled() {
            return Err(CallError::Cancelled);
        }
        let conn = self.ensure(Some(cancel))?;
        let mut params = vec![("name", Value::str(tool))];
        if !arguments.is_null() {
            params.push(("arguments", arguments));
        }
        if let Some(meta) = meta {
            params.push(("_meta", meta));
        }
        self.core.request(
            &conn,
            "tools/call",
            Value::obj(params),
            self.launch.limits.call,
            self.launch.max_outbound_line,
            Some(cancel),
        )
    }

    /// Never waits on the pipes: stdin is closed as soon as the writer is
    /// free, and the child (with its process group) is killed after
    /// `shutdown_grace` either way. A start in progress does not go live.
    fn shutdown(&self) {
        let conn = {
            let mut inner = lock(&self.core.inner);
            inner.epoch += 1;
            inner.status.up = false;
            inner.conn.take()
        };
        if let Some(conn) = conn {
            conn.closing.store(true, Ordering::SeqCst);
            conn.snapshot_live_descendants();
            conn.close_stdin();
            conn.reap(self.launch.limits.shutdown_grace);
            conn.stop_group();
            self.core
                .end(&conn, format!("{}: shut down", self.core.name));
        }
    }
}

impl Drop for StdioBackend {
    fn drop(&mut self) {
        self.shutdown();
    }
}
