use super::*;

impl Shared {
    pub(super) fn on_event(self: &Arc<Self>, name: &str, ev: BackendEvent) {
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
                            None,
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

    pub(super) fn handle_line(self: &Arc<Self>, line: &str) {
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
        if let Some(ref raw_id) = id {
            if !matches!(raw_id, Value::Str(_) | Value::Num(_) | Value::Null) {
                return self.send_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "invalid request: id must be a string, number, or null".into(),
                    None,
                );
            }
        }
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
                format!("method not found: {}", mh_core::text::summary(other, 256)),
                None,
            ),
        }
    }

    /// A relayed `notifications/message` below the level the client set.
    pub(super) fn below_log_level(&self, msg: &Value) -> bool {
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

    pub(super) fn on_set_level(&self, id: Value, params: &Value) {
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

    pub(super) fn on_notification(&self, method: &str, params: &Value) {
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

    pub(super) fn on_initialize(&self, id: Value, params: &Value) {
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

    pub(super) fn all_settled(st: &State) -> bool {
        st.slots.iter().all(|s| s.settled)
    }

    pub(super) fn reply_list(self: &Arc<Self>, id: Value) {
        let cold = {
            let mut st = lock(&self.state);
            st.listed = true;
            let tools: Vec<Value> = if mh_core::is_subagent_env() {
                st.catalog
                    .listed
                    .iter()
                    .filter(|t| {
                        t.get("name")
                            .and_then(Value::as_str)
                            .is_none_or(|n| !mh_core::is_lead_only_tool(n))
                    })
                    .cloned()
                    .collect()
            } else {
                st.catalog.listed.clone()
            };
            let result = Value::obj(vec![("tools", Value::Array(tools))]);
            // Written under the state lock so no list_changed can overtake it.
            self.send_result(id, result);
            self.retry_failed(&mut st);
            self.take_cold_probes(&mut st)
        };
        self.start_cold_discovery(cold);
    }

    pub(super) fn on_list(self: &Arc<Self>, id: Value, params: &Value) {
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

    pub(super) fn on_call(self: &Arc<Self>, id: Value, params: &Value) {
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
            Some(a) if a.as_object().is_some() => a.clone(),
            Some(_) => {
                return self.send_error(
                    id,
                    INVALID_PARAMS,
                    "tools/call: params.arguments must be a JSON object".into(),
                    None,
                );
            }
        };
        let meta = params.get("_meta").cloned();
        let is_call_wrapper = lock(&self.state).catalog.targets.get(&name) == Some(&Target::Call);
        // harness_call: from here on the call is the named tool's own, so
        // it gets everything a direct call gets (the fetch of a starting
        // backend, cancellation, counts under its name, the seal feed,
        // the job watch, the init hint, the same errors).
        if is_call_wrapper {
            match helpers::unwrap_call(&arguments) {
                Ok((tool, args)) => {
                    name = tool;
                    arguments = args;
                }
                Err(helpers::BadCall::InvalidParams(why)) => {
                    self.count("harness", text::CALL_TOOL, true);
                    return self.send_error(id, INVALID_PARAMS, why, None);
                }
                Err(helpers::BadCall::BadTool(why)) => {
                    self.count("harness", text::CALL_TOOL, true);
                    let r = text::text_result(text::bad_call(&why), true);
                    return self.send_result(id, r);
                }
            }
        }
        let name = name.as_str();
        // C1-RT-10: enforce lead-only restriction immediately on sub-agent
        // environments or explicit sub-agent caller metadata/arguments, even
        // before any cold-cache backend lookup/spawn.
        if mh_core::is_lead_only_tool(name)
            && helpers::is_subagent_caller(&arguments, meta.as_ref())
        {
            let msg = if name == "harness_measure" {
                "harness_measure is for the lead only and does not show a sub-agent figures about itself.".to_string()
            } else {
                let shown = mh_core::text::summary(name, 256);
                format!("{shown} is strictly lead-only and cannot be invoked by a sub-agent.")
            };
            let bname = self
                .owner_of(name)
                .map(|i| self.backends()[i].name())
                .unwrap_or("harness");
            self.count(bname, name, true);
            return self.send_result(id, text::text_result(msg, true));
        }
        // Atomically resolve in catalog OR check recoverability under one lock
        // so a concurrent startup fetch cannot cause a spurious `-32602` (`#537`).
        let resolved = self.resolve_or_recoverable(name);
        // When launched from $HOME (`require_project_root` with `project: None`)
        // and the backend tool is not yet cached, validate `project_root` BEFORE
        // triggering any fetch so omitted/$HOME `project_root` causes zero spawns.
        let mut fetch_dynamic_root: Option<PathBuf> = None;
        if resolved.is_err() && self.require_project_root && self.project.is_none() {
            if let Some(owner_i) = self.owner_of(name) {
                match router::resolve_required_route(&arguments, None, self.allow_home_root, true) {
                    Ok(route) => fetch_dynamic_root = route.project_root,
                    Err(why) => {
                        let bname = self.backends()[owner_i].name();
                        self.count(bname, name, true);
                        return self.send_result(id, text::text_result(why, true));
                    }
                }
            }
        }
        let pending = match resolved {
            Ok(t) => Ok(t),
            Err(Some(i)) => Err(i),
            Err(None) => {
                let msg = self.unknown_tool(name);
                return self.send_error(id, INVALID_PARAMS, msg, None);
            }
        };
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
        let needs_eof_fetch_drain = pending.is_err()
            || matches!(
                pending,
                Ok(Target::CodeImpact | Target::VerifyDiff | Target::Remember | Target::Recall)
            );
        let fetch_guard = needs_eof_fetch_drain.then(|| PendingFetchGuard::enter(self));
        let s = self.clone();
        let name = name.to_string();
        let k = key.clone();
        let spawned = self.spawn_tracked(&format!("call-{name}"), Some(id.clone()), move || {
            let _fetch_guard = fetch_guard;
            let reply = catch_unwind(AssertUnwindSafe(|| {
                let found = match pending {
                    Ok(t) => Found::Target(t),
                    Err((i, generation, busy)) => {
                        s.fetch_for_call(i, generation, busy, &name, fetch_dynamic_root, &token)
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
                let shown = mh_core::text::summary(&name, 256);
                Reply::Result(text::text_result(
                    format!(
                        "{shown} failed: the harness panicked: {}",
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
}
