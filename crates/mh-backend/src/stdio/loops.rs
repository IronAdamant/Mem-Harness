use super::*;

pub(super) fn notification(method: &str, params: Value) -> Value {
    Value::obj(vec![
        ("jsonrpc", Value::str("2.0")),
        ("method", Value::str(method)),
        ("params", params),
    ])
}

pub(super) fn clip(s: &str) -> String {
    const MAX: usize = 300;
    if s.len() <= MAX {
        return s.to_string();
    }
    let mut end = MAX;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &s[..end])
}

/// Read one line (with its `\n`, if any) into `buf`, keeping at most `keep`
/// bytes. `Ok(None)` at EOF with nothing read; `Ok(Some(true))` when the
/// line was longer than `keep`. With `drain`, the rest of an over-long line
/// is read and dropped; without it, reading stops at the limit. `busy` is
/// set as soon as any byte of the line has arrived.
pub(super) fn read_line_capped(
    r: &mut impl BufRead,
    buf: &mut Vec<u8>,
    keep: usize,
    drain: bool,
    busy: Option<&AtomicBool>,
) -> io::Result<Option<bool>> {
    buf.clear();
    let mut any = false;
    let mut over = false;
    loop {
        let (used, done) = {
            let avail = match r.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if avail.is_empty() {
                return Ok(any.then_some(over));
            }
            if !any {
                if let Some(b) = busy {
                    b.store(true, Ordering::SeqCst);
                }
            }
            any = true;
            let (chunk, done) = match avail.iter().position(|&b| b == b'\n') {
                Some(i) => (&avail[..=i], true),
                None => (avail, false),
            };
            let room = keep.saturating_sub(buf.len());
            if chunk.len() > room {
                over = true;
                buf.extend_from_slice(&chunk[..room]);
            } else {
                buf.extend_from_slice(chunk);
            }
            (chunk.len(), done)
        };
        r.consume(used);
        if done || (over && !drain) {
            return Ok(Some(over));
        }
    }
}

pub(super) fn writer_loop(conn: Arc<Conn>, mut stdin: ChildStdin, rx: Receiver<Vec<u8>>) {
    for line in rx {
        if conn.closed.load(Ordering::SeqCst) {
            break;
        }
        conn.writing.store(line.len(), Ordering::SeqCst);
        let r = stdin.write_all(&line).and_then(|()| stdin.flush());
        conn.queued.fetch_sub(line.len(), Ordering::SeqCst);
        conn.writing.store(0, Ordering::SeqCst);
        if let Err(e) = r {
            conn.note_trouble(format!("could not be written to ({e})"));
            conn.linger();
            break;
        }
    }
    // Dropping stdin here closes the pipe.
}

pub(super) fn reader_loop(core: Arc<Core>, conn: Arc<Conn>, stdout: impl Read) {
    let mut r = BufReader::with_capacity(64 * 1024, stdout);
    let mut buf = Vec::new();
    loop {
        if r.buffer().is_empty() && !conn.closed.load(Ordering::SeqCst) {
            // Nothing half-read and connection still open: the next read may wait for the server.
            conn.stdout_busy.store(false, Ordering::SeqCst);
        }
        match read_line_capped(&mut r, &mut buf, MAX_LINE, false, Some(&conn.stdout_busy)) {
            Ok(None) | Err(_) => break,
            Ok(Some(false)) => {}
            Ok(Some(true)) => {
                let what = format!("sent a stdout line longer than {} MiB", MAX_LINE >> 20);
                eprintln!("[{}] `{}` {what}; stopping it", core.name, conn.label);
                conn.note_trouble(what);
                conn.closed.store(true, Ordering::SeqCst);
                conn.kill();
                break;
            }
        }
        if conn.ended.load(Ordering::SeqCst) {
            break;
        }
        {
            let text = String::from_utf8_lossy(&buf);
            let line = text.trim();
            if !line.is_empty() {
                match mh_json::parse(line) {
                    Ok(msg) => core.handle(&conn, msg),
                    Err(e) => {
                        eprintln!(
                            "[{}] skipping an unparseable line from the server ({e}): {}",
                            core.name,
                            clip(line)
                        );
                        // When it was the reply to a call, fail that call now
                        // instead of letting it wait out its whole limit. A
                        // request from the server (it has a "method") carries
                        // the server's own ids, so it is no reply of ours.
                        let seen = mh_json::peek(line);
                        let waiter = seen
                            .id
                            .filter(|_| !seen.method)
                            .and_then(|id| id.as_i64())
                            .and_then(|n| u64::try_from(n).ok())
                            .and_then(|n| lock(&conn.pending).waiting.remove(&n));
                        if let Some(w) = waiter {
                            let _ = w.tx.send(Err(CallError::Rpc {
                                code: -32700,
                                message: format!(
                                    "{} sent a reply that is not valid JSON ({e})",
                                    core.name
                                ),
                                data: None,
                            }));
                        }
                    }
                }
            }
        }
        if buf.capacity() > READ_BUF_KEEP {
            buf = Vec::new();
        }
    }
    conn.stdout_done.store(true, Ordering::SeqCst);
    conn.stdout_busy.store(false, Ordering::SeqCst);
    conn.linger();
}

pub(super) fn stderr_loop(name: String, conn: Arc<Conn>, stderr: impl Read) {
    let mut r = BufReader::new(stderr);
    let mut buf = Vec::new();
    loop {
        let over = match read_line_capped(&mut r, &mut buf, STDERR_LINE_MAX, true, None) {
            Ok(None) | Err(_) => break,
            Ok(Some(over)) => over,
        };
        let mut line = String::from_utf8_lossy(&buf).trim_end().to_string();
        if over {
            line.push_str(" [line cut]");
        }
        eprintln!("[{name}] {line}");
        let mut t = lock(&conn.tail);
        if t.len() == STDERR_LINES {
            t.pop_front();
        }
        t.push_back(line);
    }
    conn.stderr_done.store(true, Ordering::SeqCst);
}

/// Notices the exit (independently of stdout EOF), stops the process
/// group and ends the connection.
pub(super) fn waiter_loop(core: Arc<Core>, conn: Arc<Conn>) {
    let mut fast_until: Option<Instant> = None;
    let status = loop {
        {
            let mut child = lock(&conn.child);
            match child.try_wait() {
                Ok(Some(st)) => break st.to_string(),
                Ok(None) => {}
                Err(e) => break format!("exit status unknown: {e}"),
            }
        }
        let lingered = lock(&conn.linger_from).is_some_and(|at| at.elapsed() >= LINGER);
        if lingered {
            conn.kill();
        }
        let poll = if fast_until.is_some_and(|t| Instant::now() < t) {
            WAIT_POLL_FAST
        } else {
            WAIT_POLL_IDLE
        };
        let mut woken = lock(&conn.wake);
        if !*woken {
            woken = wait_on(&conn.wake_cv, woken, poll);
        }
        if std::mem::take(&mut *woken) {
            // Stdout ended, stdin closed or a kill: the exit is near (or
            // the linger kill is due), so look often for a while.
            fast_until = Some(Instant::now() + LINGER + Duration::from_secs(1));
        }
    };
    conn.closed.store(true, Ordering::SeqCst);
    // Whatever it left running goes too; that also closes the pipes they
    // inherited, so the reader and stderr threads reach EOF.
    conn.stop_group();
    if conn.ended.load(Ordering::SeqCst) {
        return;
    }
    // Let the reader route the last replies and the stderr thread catch the
    // last lines (the reason it exited). A process holding a pipe open
    // (`keep_children`, or one that left the group) delays this by `DRAIN`
    // at most, except while a reply is being read: that one is waited for
    // as long as the calls waiting for it would wait.
    let drain_until = Instant::now() + DRAIN;
    loop {
        let out = conn.stdout_done.load(Ordering::SeqCst);
        if out && conn.stderr_done.load(Ordering::SeqCst) {
            break;
        }
        let now = Instant::now();
        if now >= drain_until
            && (out
                || !conn.stdout_busy.load(Ordering::SeqCst)
                || conn.last_deadline().is_none_or(|u| now >= u))
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    let killed = if conn.killed.load(Ordering::SeqCst) {
        ", killed"
    } else {
        ""
    };
    let trouble = lock(&conn.trouble).clone();
    let reason = match trouble {
        Some(t) => format!(
            "{}: `{}` {t}; it exited ({status}{killed}){}",
            core.name,
            conn.label,
            conn.tail_text()
        ),
        None => format!(
            "{}: `{}` exited ({status}{killed}){}",
            core.name,
            conn.label,
            conn.tail_text()
        ),
    };
    core.end(&conn, reason);
}
