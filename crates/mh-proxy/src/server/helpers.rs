use super::*;

pub(super) enum Line {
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
/// [`read_line_capped`] returns `TooLong`: 8 KiB prefix for top-level `"id"` extraction (`MR2-L-10`).
const TOO_LONG_PREFIX: usize = 8 * 1024;

pub(super) fn read_line_capped<R: BufRead>(
    r: &mut R,
    buf: &mut Vec<u8>,
    cap: usize,
) -> io::Result<Line> {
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
        if mh_backend::shutdown_requested() {
            return Ok(Line::Eof);
        }
        let (used, done) = {
            let avail = match r.fill_buf() {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    if mh_backend::shutdown_requested() {
                        return Ok(Line::Eof);
                    }
                    continue;
                }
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
pub(super) fn reply_error(r: &Reply) -> String {
    match r {
        Reply::Result(v) => first_text(v),
        Reply::Error(_, m, _) => m.clone(),
        Reply::None => String::new(),
    }
}

/// Does a property's schema take an array (`type` "array" or a list
/// holding it)?
pub(super) fn wants_array(schema: &Value) -> bool {
    type_has(schema, "array")
}

/// Does a property's schema also take a string? Then a string is left as is.
pub(super) fn wants_string(schema: &Value) -> bool {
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

pub(super) fn result_failed(v: &Value) -> bool {
    v.get("isError").and_then(Value::as_bool) == Some(true)
}

/// A reply that tells of a failure (an `isError` result or a JSON-RPC error).
pub(super) fn reply_failed(r: &Reply) -> bool {
    match r {
        Reply::Result(v) => result_failed(v),
        Reply::Error(..) => true,
        Reply::None => false,
    }
}

/// The first text item of a tool result.
pub(super) fn first_text(v: &Value) -> String {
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

pub(super) fn panic_text(p: &(dyn Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no message".into())
}

/// How long to wait before retrying after `failures` failed fetches in a row.
pub(super) fn backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(16);
    (RETRY_FIRST * (1u32 << shift)).min(RETRY_MAX)
}

pub(super) enum BadCall {
    BadTool(String),
    InvalidParams(String),
}

fn is_lead_label(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "main" | "lead" | "coordinator" | "operator" | "human"
    )
}

fn truthy_flag(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Str(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
        Value::Num(n) => n.trim() == "1",
        _ => false,
    }
}

/// True when the active server environment OR explicit caller arguments /
/// JSON-RPC `_meta` identify a sub-agent rather than the lead (`C1-RT-10`).
/// Deliberately ignores normal tool target parameters (like `legatus`'s worker
/// `role`) so legitimate lead calls are never falsely blocked.
pub(super) fn is_subagent_caller(args: &Value, meta: Option<&Value>) -> bool {
    if mh_core::is_subagent_env() {
        return true;
    }
    let check_caller_obj = |obj: &Value, include_bare_meta_keys: bool| -> bool {
        for flag in ["is_subagent", "isSubagent", "subagent"] {
            if obj.get(flag).is_some_and(truthy_flag) {
                return true;
            }
        }
        for key in [
            "caller_role",
            "agent_role",
            "callerRole",
            "agentRole",
            "subagent_id",
            "subagentId",
            "caller_agent_id",
            "callerAgentId",
        ] {
            if let Some(s) = obj.get(key).and_then(Value::as_str) {
                if !is_lead_label(s) {
                    return true;
                }
            }
        }
        if include_bare_meta_keys {
            for key in ["agent_id", "agentId", "role"] {
                if let Some(s) = obj.get(key).and_then(Value::as_str) {
                    if !is_lead_label(s) {
                        return true;
                    }
                }
            }
        }
        false
    };
    if check_caller_obj(args, false) {
        return true;
    }
    if let Some(m) = args.get("_meta") {
        if check_caller_obj(m, true) {
            return true;
        }
    }
    if let Some(m) = meta {
        if check_caller_obj(m, true) {
            return true;
        }
        if let Some(caller) = m.get("caller") {
            if check_caller_obj(caller, true) {
                return true;
            }
        }
    }
    false
}

/// A `harness_call`'s own arguments: the tool to run and its arguments
/// (absent or null is `{}`, as for a direct call; non-object `arguments` is
/// rejected with `-32602` invalid params).
pub(super) fn unwrap_call(args: &Value) -> Result<(String, Value), BadCall> {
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

impl Shared {
    pub(super) fn backends(&self) -> &[Arc<dyn Backend>] {
        self.backends.get().map(Vec::as_slice).unwrap_or(&[])
    }

    pub(super) fn index_of(&self, name: &str) -> Option<usize> {
        self.backends().iter().position(|b| b.name() == name)
    }

    // ---- output ----

    pub(super) fn write(&self, msg: &Value) {
        let mut line = msg.to_json();
        line.push('\n');
        let mut out = lock(&self.out);
        if let Err(e) = out.write_all(line.as_bytes()).and_then(|_| out.flush()) {
            if !self.closing.load(Ordering::SeqCst) {
                log(&format!("writing to the client failed: {e}"));
            }
        }
    }

    pub(super) fn send_result(&self, id: Value, result: Value) {
        self.write(&Value::obj(vec![
            ("jsonrpc", Value::str("2.0")),
            ("id", id),
            ("result", result),
        ]));
    }

    pub(super) fn send_error(&self, id: Value, code: i64, message: String, data: Option<Value>) {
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

    pub(super) fn send(&self, id: Value, reply: Reply) {
        match reply {
            Reply::Result(r) => self.send_result(id, r),
            Reply::Error(code, msg, data) => self.send_error(id, code, msg, data),
            Reply::None => {}
        }
    }

    // ---- threads ----

    /// Run `f` on a new thread counted as in flight. On failure to spawn,
    /// answers `id` (if any) with an internal error and returns false.
    pub(super) fn spawn_tracked(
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

    pub(super) fn effective_cache_dir(&self) -> Option<PathBuf> {
        self.schema_cache_dir
            .clone()
            .or_else(schema_cache::default_dir)
    }

    /// Resolve the harness `_harness/` data directory for `eff_project` (`MH2-4`):
    /// uses `self.data_dir` when targeting the startup repo, or computes
    /// `inbox::harness_dir(target)` whenever routed to a different repo (or when
    /// started from `$HOME` with `self.data_dir == None`).
    pub(super) fn effective_data_dir(&self, eff_project: Option<&Path>) -> Option<PathBuf> {
        match (eff_project, self.project.as_deref()) {
            (Some(target), Some(base)) if router::same_root(target, base) => self.data_dir.clone(),
            (Some(target), _) => inbox::harness_dir(target),
            (None, _) => self.data_dir.clone(),
        }
    }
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
