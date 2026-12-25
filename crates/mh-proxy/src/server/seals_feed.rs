use super::*;

pub(super) struct SealFeedCall<'a> {
    pub(super) tool: &'a str,
    pub(super) backend: usize,
    pub(super) own: &'a str,
    pub(super) bare: &'a str,
    pub(super) agent: String,
    pub(super) reply: &'a Value,
    pub(super) routed_project: Option<PathBuf>,
}

impl Shared {
    /// `seal_put`) is not switched off.
    pub(super) fn feed_on(&self) -> bool {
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
    pub(super) fn why_no_seal_put(&self, h: usize) -> String {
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
    pub(super) fn feed_failed(&self, tool: &str, why: String) {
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
    pub(super) fn feed_seals(self: &Arc<Self>, call: SealFeedCall<'_>) {
        let SealFeedCall {
            tool,
            backend,
            own,
            bare,
            agent,
            reply,
            routed_project,
        } = call;
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        let source_bname = self.backends()[backend].name().to_string();
        let Some(feed) = jobs::payload(reply).map(|p| seals::plan(&source_bname, bare, &p, &agent))
        else {
            return;
        };
        let Some(h) = self.index_of(seals::HUB).filter(|_| !feed.is_empty()) else {
            return;
        };
        // For the primary project, skip early ONLY when the startup hub has
        // actually been probed or loaded from cache (`!cold_probe && (spawned || from_cache)`)
        // and listed tools without `seal_put` (`C2-CB-5`). Never bail out on an
        // unprobed lazy-spawn cold-cache slot!
        if routed_project.is_none() {
            let missing = {
                let st = lock(&self.state);
                let slot = &st.slots[h];
                let tools_known = !slot.cold_probe && (slot.spawned || slot.from_cache);
                slot.settled
                    && tools_known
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
            turn.wait();
            let sink = s
                .event_sink
                .get()
                .cloned()
                .unwrap_or_else(|| Arc::new(|_: &str, _: BackendEvent| {}));
            let mut items = feed.items;
            if !feed.fetch.is_empty() {
                let mut _pool_lease: Option<router::PoolLease> = None;
                let mut _primary_lease: Option<PrimaryLease> = None;
                let lib: Arc<dyn Backend> = if let Some(ref target_root) = routed_project {
                    match s
                        .dynamic_pool
                        .checkout(&s.cfg, target_root, &source_bname, sink.clone())
                    {
                        Ok(lease) => {
                            let b = lease.backend().clone();
                            if !b.status().up {
                                if let Err(e) = b.start() {
                                    s.feed_failed(&tool, format!("{get}: {e}"));
                                    return;
                                }
                            }
                            _pool_lease = Some(lease);
                            b
                        }
                        Err(e) => {
                            s.feed_failed(&tool, format!("{get}: {e}"));
                            return;
                        }
                    }
                } else {
                    _primary_lease = Some(s.acquire_primary_lease(backend));
                    s.backends()[backend].clone()
                };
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
            let mut _hub_pool_lease: Option<router::PoolLease> = None;
            let mut _hub_primary_lease: Option<PrimaryLease> = None;
            let hub: Arc<dyn Backend> = if let Some(ref target_root) = routed_project {
                match s
                    .dynamic_pool
                    .checkout(&s.cfg, target_root, seals::HUB, sink)
                {
                    Ok(lease) => {
                        let b = lease.backend().clone();
                        if !b.status().up {
                            if let Err(e) = b.start() {
                                s.feed_failed(&tool, e.to_string());
                                return;
                            }
                        }
                        _hub_pool_lease = Some(lease);
                        b
                    }
                    Err(e) => {
                        s.feed_failed(&tool, e);
                        return;
                    }
                }
            } else {
                _hub_primary_lease = Some(s.acquire_primary_lease(h));
                let primary_hub = s.backends()[h].clone();
                if !primary_hub.status().up {
                    if let Err(e) = primary_hub.start() {
                        s.feed_failed(&tool, e.to_string());
                        return;
                    }
                }
                {
                    let mut st = lock(&s.state);
                    st.slots[h].spawned = true;
                    st.slots[h].keep_alive = true;
                    st.slots[h].last_used = Some(Instant::now());
                }
                primary_hub
            };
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
    pub(super) fn bare_name<'a>(&self, backend: &str, tool: &'a str) -> &'a str {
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

    pub(super) fn count(&self, backend: &str, tool: &str, failed: bool) {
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

    pub(super) fn save_usage(&self, ended: bool) {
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
    pub(super) fn failures_json(&self) -> Value {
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

    pub(super) fn usage_json(&self) -> Value {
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
}
