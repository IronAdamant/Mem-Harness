use super::*;

pub(super) struct ReplyCtx<'a> {
    pub(super) backend: usize,
    pub(super) bare: &'a str,
    pub(super) name: &'a str,
    pub(super) project: Option<&'a Path>,
    pub(super) eff_data_dir: Option<&'a Path>,
    pub(super) routed_project: Option<&'a Path>,
    pub(super) args: Option<&'a Value>,
    pub(super) reply: &'a Value,
}

impl Shared {
    /// After a backend's reply reached the agent: record per-diff verdicts and
    /// verification contracts into the ROUTED repo's `_harness/` (`eff_data_dir`),
    /// collect finished jobs, or watch early-returned jobs on the routed backend (`MH2-4`).
    pub(super) fn after_reply(self: &Arc<Self>, ctx: ReplyCtx<'_>) {
        let ReplyCtx {
            backend: i,
            bare,
            name,
            project,
            eff_data_dir,
            routed_project,
            args,
            reply: v,
        } = ctx;
        let p = jobs::payload(v);
        let gate_tool = match (self.backends()[i].name(), bare) {
            ("trammel", "verify_step") => Some("trammel_verify_step"),
            ("chisel", "record_result") => Some("chisel_record_result"),
            ("chisel", "diff_impact") => Some("chisel_diff_impact"),
            ("chisel", "runner_gate") => Some("chisel_runner_gate"),
            _ => None,
        };
        if let Some(tool_name) = gate_tool {
            mh_hooks::gates::observe_proxy_result(
                project,
                eff_data_dir,
                tool_name,
                args,
                result_failed(v),
                p.as_ref(),
            );
        } else if bare == "diff_impact" && !result_failed(v) {
            if let (Some(dir), Some(vc)) = (
                eff_data_dir,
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
                        self.collected(i, &id, eff_data_dir);
                    }
                }
            }
            "cancel_job" => {
                if let Some(id) = arg_id {
                    self.collected(i, &id, eff_data_dir);
                }
            }
            _ => {
                let Some((id, status)) = p.as_ref().and_then(jobs::job_of) else {
                    return;
                };
                if jobs::running(status.as_deref()) && !result_failed(v) {
                    self.watch(
                        i,
                        &id,
                        name,
                        eff_data_dir.map(Path::to_path_buf),
                        routed_project.map(Path::to_path_buf),
                    );
                }
            }
        }
    }

    pub(super) fn collected(&self, i: usize, id: &str, eff_data_dir: Option<&Path>) {
        let _g = lock(&self.inbox_lock);
        self.jobs.collect(i, id);
        let stored = lock(&self.job_data_dirs).remove(&(i, id.to_string()));
        if let Some(dir) = eff_data_dir
            .or(stored.as_deref())
            .or(self.data_dir.as_deref())
        {
            inbox::remove(&inbox::dir(dir), self.backends()[i].name(), id);
        }
    }

    pub(super) fn status_tool_of(&self, i: usize) -> Option<String> {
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

    pub(super) fn watch(
        self: &Arc<Self>,
        i: usize,
        id: &str,
        tool: &str,
        eff_data_dir: Option<PathBuf>,
        routed_project: Option<PathBuf>,
    ) {
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        let Some(status_tool) = self.status_tool_of(i) else {
            return;
        };
        let Some(token) = self.jobs.add(i, id, tool, inbox::utc_now()) else {
            return;
        };
        if let Some(ref d) = eff_data_dir {
            lock(&self.job_data_dirs).insert((i, id.to_string()), d.clone());
        }
        let me = self.clone();
        let id = id.to_string();
        let spawned = thread::Builder::new()
            .name(format!("mh-job-{}", self.backends()[i].name()))
            .spawn(move || {
                me.watch_loop(
                    i,
                    &id,
                    &status_tool,
                    &token,
                    eff_data_dir.as_deref(),
                    routed_project.as_deref(),
                )
            });
        if let Err(e) = spawned {
            log(&format!("cannot start a thread to wait on a job: {e}"));
        }
    }

    pub(super) fn pause(&self, d: Duration, token: &CancelToken) {
        let end = Instant::now() + d;
        let mut st = lock(&self.state);
        loop {
            let now = Instant::now();
            if now >= end || self.closing.load(Ordering::SeqCst) || token.is_cancelled() {
                return;
            }
            let step = (end - now).min(Duration::from_millis(200));
            st = self
                .state_cv
                .wait_timeout(st, step)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub(super) fn watch_loop(
        self: &Arc<Self>,
        i: usize,
        id: &str,
        status_tool: &str,
        token: &CancelToken,
        eff_data_dir: Option<&Path>,
        routed_project: Option<&Path>,
    ) {
        let bname = self.backends()[i].name().to_string();
        let sink = self
            .event_sink
            .get()
            .cloned()
            .unwrap_or_else(|| Arc::new(|_: &str, _: BackendEvent| {}));
        let deadline = Instant::now() + self.job_max;
        let mut with_wait = true;
        let mut failures = 0u32;
        loop {
            if self.closing.load(Ordering::SeqCst) || token.is_cancelled() {
                return;
            }
            if self.jobs.is_collected(i, id) {
                self.jobs.finish(i, id);
                lock(&self.job_data_dirs).remove(&(i, id.to_string()));
                return;
            }
            if Instant::now() >= deadline {
                let hours = self.job_max.as_secs() / 3600;
                return self.finish_job(
                    i,
                    id,
                    "unknown",
                    format!("still running after {hours} h; the harness stopped waiting on it"),
                    eff_data_dir,
                );
            }
            let mut args = Value::obj(vec![("job_id", Value::str(id))]);
            if with_wait {
                args.set("waitSeconds", Value::int(self.job_wait_s as i64));
            }
            let asked = Instant::now();
            let res = if let Some(target_root) = routed_project {
                match self
                    .dynamic_pool
                    .checkout(&self.cfg, target_root, &bname, sink.clone())
                {
                    Ok(lease) => {
                        let pooled = lease.backend().clone();
                        if !pooled.status().up {
                            if let Err(e) = pooled.start() {
                                Err(CallError::Unavailable(e.to_string()))
                            } else {
                                catch_unwind(AssertUnwindSafe(|| {
                                    pooled.call_tool(status_tool, args, None, token)
                                }))
                                .unwrap_or_else(|p| {
                                    Err(CallError::Unavailable(panic_text(p.as_ref())))
                                })
                            }
                        } else {
                            catch_unwind(AssertUnwindSafe(|| {
                                pooled.call_tool(status_tool, args, None, token)
                            }))
                            .unwrap_or_else(|p| Err(CallError::Unavailable(panic_text(p.as_ref()))))
                        }
                    }
                    Err(e) => Err(CallError::Unavailable(e)),
                }
            } else {
                let _lease = self.acquire_primary_lease(i);
                let b = self.backends()[i].clone();
                catch_unwind(AssertUnwindSafe(|| {
                    b.call_tool(status_tool, args, None, token)
                }))
                .unwrap_or_else(|p| Err(CallError::Unavailable(panic_text(p.as_ref()))))
            };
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
                        return self.finish_job(i, id, end, summary, eff_data_dir);
                    }
                    if result_failed(&v) || status.is_none() {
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
                                eff_data_dir,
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
                            "{bname} stopped before the job ended ({}); its result is gone. Run it again.",
                            jobs::clip(&why, 120)
                        ),
                        eff_data_dir,
                    );
                }
                Err(CallError::Timeout(_)) => continue,
                Err(CallError::Rpc { message, .. }) => {
                    if with_wait {
                        with_wait = false;
                        continue;
                    }
                    return self.finish_job(
                        i,
                        id,
                        "not_found",
                        jobs::clip(&message, 200),
                        eff_data_dir,
                    );
                }
            }
            let spent = asked.elapsed();
            if spent < self.job_poll {
                self.pause(self.job_poll - spent, token);
            }
        }
    }

    pub(super) fn finish_job(
        &self,
        i: usize,
        id: &str,
        status: &str,
        summary: String,
        data_dir_override: Option<&Path>,
    ) {
        if let Some(t) = self.jobs.token(i, id) {
            t.cancel();
        }
        let status_tool = self.status_tool_of(i);
        let _g = lock(&self.inbox_lock);
        let stored_dir = lock(&self.job_data_dirs).remove(&(i, id.to_string()));
        let Some((tool, started_at)) = self.jobs.finish(i, id) else {
            return;
        };
        let target_dir = data_dir_override
            .or(stored_dir.as_deref())
            .or(self.data_dir.as_deref());
        let Some(dir) = target_dir else { return };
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
}
