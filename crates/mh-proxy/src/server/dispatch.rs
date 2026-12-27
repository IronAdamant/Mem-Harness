use super::*;

impl Shared {
    pub(super) fn call(
        self: &Arc<Self>,
        name: &str,
        target: Target,
        arguments: Value,
        meta: Option<Value>,
        token: &CancelToken,
    ) -> Reply {
        // C1-RT-10: enforce lead-only restriction on active subagent env AND
        // explicit subagent caller metadata/arguments. Note on shared-server
        // isolation: when a host shares one lead MCP process with subagents,
        // per-call host `PreToolUse` hooks enforce `subagentId`/`agent_id`
        // isolation without falsely breaking normal lead calls when no subagent
        // env or caller marker is present.
        if mh_core::is_lead_only_tool(name)
            && helpers::is_subagent_caller(&arguments, meta.as_ref())
        {
            let msg = if name == "harness_measure" {
                "harness_measure is for the lead only and does not show a sub-agent figures about itself.".to_string()
            } else {
                let shown = mh_core::text::summary(name, 256);
                format!("{shown} is strictly lead-only and cannot be invoked by a sub-agent.")
            };
            let bname = match &target {
                Target::Backend(i, _) => self.backends()[*i].name(),
                _ => "harness",
            };
            self.count(bname, name, true);
            return Reply::Result(text::text_result(msg, true));
        }
        let native = |r: Result<Value, String>| match r {
            Ok(v) => Reply::Result(v),
            Err(t) => Reply::Result(text::text_result(t, true)),
        };
        let reply = match target {
            Target::Status => native(
                self.status_json(&arguments)
                    .map(|v| text::text_result(v.to_json(), false)),
            ),
            Target::Ask => native(self.run_ask(&arguments)),
            Target::Template => native(self.run_template(&arguments)),
            Target::LintBrief => native(self.run_lint(&arguments)),
            Target::CodeImpact | Target::VerifyDiff | Target::Remember | Target::Recall => {
                self.run_facade(&target, &arguments, token)
            }
            // Unwrapped in on_call; only a call naming itself gets here.
            Target::Call => native(Err(text::bad_call("it cannot call itself"))),
            Target::Native(i) => {
                let run = self.natives[i].run.clone();
                match catch_unwind(AssertUnwindSafe(|| run(arguments))) {
                    Ok(r) => native(r),
                    Err(_) => {
                        let shown = mh_core::text::summary(name, 256);
                        Reply::Result(text::text_result(
                            format!("{shown} failed: the harness tool panicked"),
                            true,
                        ))
                    }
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
    pub(super) fn note_call(
        &self,
        backend: &str,
        tool: &str,
        agent: &str,
        shape: &str,
        reply: &Reply,
    ) {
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
    pub(super) fn save_faults(&self, f: &Faults) {
        if let Some(dir) = &self.data_dir {
            if let Err(e) = faults::save(dir, f) {
                log(&e);
            }
        }
    }

    pub(super) fn call_backend(
        self: &Arc<Self>,
        name: &str,
        i: usize,
        tool: &str,
        arguments: Value,
        meta: Option<Value>,
        token: &CancelToken,
    ) -> Reply {
        let primary = self.backends()[i].clone();
        let bname = primary.name();
        // C2-CB-1: cap outbound backend JSON-RPC lines before spawning/writing
        // (`<= 4 MiB` default, `<= 1 MiB` for `hub`), returning an immediate
        // `-32600` error to the caller instead of hanging on backend `id: null`.
        let max_out = backend_max_outbound_line(bname);
        let est_wire = tool.len()
            + arguments.to_json().len()
            + meta.as_ref().map_or(0, |m| m.to_json().len())
            + 96;
        if est_wire > max_out {
            self.count(bname, name, true);
            return Reply::Error(
                INVALID_REQUEST,
                format!(
                    "{bname}: request exceeds maximum outbound line size ({est_wire} > {max_out} bytes)"
                ),
                None,
            );
        }
        let route = match router::resolve_required_route(
            &arguments,
            self.project.as_deref(),
            self.allow_home_root,
            self.require_project_root,
        ) {
            Ok(r) => r,
            Err(why) => {
                let r = Reply::Result(text::text_result(why, true));
                self.count(bname, name, true);
                return r;
            }
        };
        let use_dynamic = match (&route.project_root, &self.project) {
            (Some(target), Some(base)) => !router::same_root(target, base),
            (Some(_), None) => true,
            _ => false,
        };
        let mut _pool_lease: Option<router::PoolLease> = None;
        let mut _primary_lease: Option<PrimaryLease> = None;
        let b: Arc<dyn Backend> = if use_dynamic {
            let target_root = route.project_root.as_deref().unwrap();
            let sink = self
                .event_sink
                .get()
                .cloned()
                .unwrap_or_else(|| Arc::new(|_: &str, _: BackendEvent| {}));
            match self
                .dynamic_pool
                .checkout(&self.cfg, target_root, bname, sink)
            {
                Ok(lease) => {
                    let pooled = lease.backend().clone();
                    if !pooled.status().up {
                        if let Err(e) = pooled.start() {
                            let r = Reply::Result(text::text_result(
                                text::unavailable(name, bname, &e.to_string()),
                                true,
                            ));
                            self.count(bname, name, true);
                            return r;
                        }
                    }
                    _pool_lease = Some(lease);
                    pooled
                }
                Err(why) => {
                    let r = Reply::Result(text::text_result(
                        text::unavailable(name, bname, &why),
                        true,
                    ));
                    self.count(bname, name, true);
                    return r;
                }
            }
        } else {
            // Acquire primary lease atomically BEFORE checking start / calling tool
            // so `idle_reap_loop` can never race `b.shutdown()` mid-request.
            let lease = self.acquire_primary_lease(i);
            let needs_start = {
                let st = lock(&self.state);
                self.lazy_spawn && !st.slots[i].spawned && !primary.status().up
            };
            if needs_start {
                if let Err(e) = primary.start() {
                    let r = Reply::Result(text::text_result(
                        text::unavailable(name, bname, &e.to_string()),
                        true,
                    ));
                    self.count(bname, name, true);
                    return r;
                }
            }
            {
                let mut st = lock(&self.state);
                st.slots[i].spawned = true;
                st.slots[i].keep_alive = true;
                st.slots[i].last_used = Some(Instant::now());
            }
            _primary_lease = Some(lease);
            primary.clone()
        };

        let tool_def = {
            let st = lock(&self.state);
            st.catalog
                .tools
                .iter()
                .find(|t| t.get("name").and_then(Value::as_str) == Some(name))
                .cloned()
        };
        let mut arguments = router::filter_routing_args(&arguments, tool_def.as_ref());
        if route.allow_home_root
            && route
                .project_root
                .as_deref()
                .is_some_and(mh_core::project::is_refused_root)
        {
            let schema = tool_def.as_ref().and_then(|d| d.get("inputSchema"));
            let strict = schema
                .and_then(|s| s.get("additionalProperties"))
                .and_then(Value::as_bool)
                == Some(false);
            let declared = schema
                .and_then(|s| s.get("properties"))
                .is_some_and(|p| p.get("allow_home_root").is_some());
            if !strict || declared {
                arguments.set("allow_home_root", Value::Bool(true));
            }
        }
        self.fix_array_strings(name, &mut arguments);
        // For the standing faults: who the arguments name and their shape.
        let fault_agent = seals::agent_of(&arguments, "");
        let fault_shape = faults::shape(&arguments);
        // Job calls and chisel diff_impact/runner_gate need their arguments after the reply.
        let bare = self.bare_name(b.name(), tool);
        let job_args = matches!(
            bare,
            "job_status" | "cancel_job" | "diff_impact" | "runner_gate"
        )
        .then(|| arguments.clone());
        // A Libellus or Relatum write: its seals go to the hub afterwards.
        let feed_for = (seals::fed(b.name(), bare) && self.feed_on())
            .then(|| seals::agent_of(&arguments, &self.cfg.main_agent));
        let eff_project = route.project_root.as_deref().or(self.project.as_deref());
        let eff_data_dir = self.effective_data_dir(eff_project);
        let routed_project = use_dynamic.then(|| route.project_root.clone()).flatten();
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
                        self.after_reply(jobs_watch::ReplyCtx {
                            backend: i,
                            bare,
                            name,
                            project: eff_project,
                            eff_data_dir: eff_data_dir.as_deref(),
                            routed_project: routed_project.as_deref(),
                            args: job_args.as_ref(),
                            reply: &v,
                        });
                    }
                    if let (Some(agent), false) = (feed_for, result_failed(&v)) {
                        self.feed_seals(seals_feed::SealFeedCall {
                            tool: name,
                            backend: i,
                            own: tool,
                            bare,
                            agent,
                            reply: &v,
                            routed_project,
                        });
                    }
                    if result_failed(&v) && !jobs::is_indexing_reply(&v) {
                        self.add_init_hint(eff_project, b.name(), name, &mut v);
                    }
                    // C2-RT-10 & C2-RT-11: centralize secret redaction + prompt-sentinel
                    // defanging (`<tool_output>`, `<system>`, `<instructions>`,
                    // `<untrusted_source>`) for ALL backend passthrough replies
                    // (direct + `harness_call`).
                    let v = mh_core::redact::sanitize_passthrough_json(v);
                    Reply::Result(v)
                }
                Err(CallError::Rpc {
                    code,
                    message,
                    data,
                }) => Reply::Error(
                    code,
                    mh_core::redact::sanitize_passthrough_text(&message),
                    data.map(mh_core::redact::sanitize_passthrough_json),
                ),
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
            // Bug 2: never log structured `status: "indexing"` responses into
            // `failures.by_backend` or increment backend error counts.
            let is_indexing = match &reply {
                Reply::Result(v) => jobs::is_indexing_reply(v),
                _ => false,
            };
            let is_failure = !is_indexing && reply_failed(&reply);
            self.count(b.name(), name, is_failure);
            if is_indexing {
                lock(&self.faults).count(b.name(), None);
            } else {
                self.note_call(b.name(), name, &fault_agent, &fault_shape, &reply);
            }
        }
        reply
    }

    /// A JSON array sent as a string where the tool's schema wants an array
    /// (`{"ids": "[\"a\", \"b\"]"}`, as some hosts send one) is read as the
    /// array. A field report: 106 of a session's failed `relatum_get` calls
    /// were this. Any other value is left as it is, for the tool to judge.
    pub(super) fn fix_array_strings(&self, name: &str, args: &mut Value) {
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
}
