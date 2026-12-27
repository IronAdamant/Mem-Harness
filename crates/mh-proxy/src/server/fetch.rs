use super::*;

impl Shared {
    /// Rebuild the catalog from the slots; true when it changed.
    pub(super) fn rebuild(&self, st: &mut State) -> bool {
        let names: Vec<&str> = self.backends().iter().map(|b| b.name()).collect();
        let lists: Vec<(&str, &[Value])> = names
            .iter()
            .zip(st.slots.iter())
            .map(|(n, s)| (*n, s.tools.as_slice()))
            .collect();
        let (cat, notes) =
            Catalog::build_for_host(&self.cfg, &self.host_profile, &self.native_defs, &lists);
        for note in notes {
            if st.logged.insert(note.clone()) {
                log(&note);
            }
        }
        let changed = cat.json != st.catalog.json;
        // Short-list entries that match nothing, once every backend has
        // answered (an entry under a starting or cold-probing one may match yet).
        if st
            .slots
            .iter()
            .all(|s| s.settled && !s.cold_probe && !s.fetching)
        {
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
    pub(super) fn rebuild_and_notify(&self, st: &mut State) {
        if self.rebuild(st) && st.initialized && st.listed && !self.closing.load(Ordering::SeqCst) {
            self.write(&Value::obj(vec![
                ("jsonrpc", Value::str("2.0")),
                ("method", Value::str("notifications/tools/list_changed")),
            ]));
        }
    }

    /// Mark a fetch of backend `i` as running; returns its generation.
    /// Called with the state lock held, so two callers never both start one.
    pub(super) fn begin_fetch(st: &mut State, i: usize) -> u64 {
        let slot = &mut st.slots[i];
        slot.generation += 1;
        slot.fetching = true;
        slot.generation
    }

    /// Begin a fetch of backend `i` and run it on a thread of its own.
    pub(super) fn spawn_fetch(
        self: &Arc<Self>,
        st: &mut State,
        i: usize,
        start_first: bool,
        what: &str,
    ) {
        self.spawn_fetch_in(st, i, start_first, what, None);
    }

    /// [`spawn_fetch`] with an optional explicit dynamic `project_root` (used when
    /// the server started from `$HOME` with `project: None` and a call supplies a
    /// valid non-`$HOME` `project_root` on a cold schema cache).
    pub(super) fn spawn_fetch_in(
        self: &Arc<Self>,
        st: &mut State,
        i: usize,
        start_first: bool,
        what: &str,
        dynamic_root: Option<PathBuf>,
    ) {
        let generation = Self::begin_fetch(st, i);
        let s = self.clone();
        let name = format!("mh-{what}-{}", self.backends()[i].name());
        let spawned = thread::Builder::new()
            .name(name)
            .spawn(move || s.run_fetch(i, generation, start_first, false, dynamic_root));
        if let Err(e) = spawned {
            let slot = &mut st.slots[i];
            slot.settled = true;
            slot.fetching = false;
            slot.cold_probe = false;
            slot.error = Some(format!("cannot start a thread: {e}"));
            slot.failures += 1;
            slot.retry_at = Some(Instant::now() + backoff(slot.failures));
            self.state_cv.notify_all();
        }
    }

    /// Collect installed cold-cache slots that still need one non-blocking
    /// background schema discovery probe so fresh installs and binary upgrades
    /// expose backend tools automatically via `notifications/tools/list_changed`.
    /// Never runs cold probes when started from `$HOME` (`require_project_root`
    /// with `project: None` and `!allow_home_root`).
    pub(super) fn take_cold_probes(&self, st: &mut State) -> Vec<usize> {
        if !self.lazy_spawn
            || st.cold_discovery_started
            || self.closing.load(Ordering::SeqCst)
            || self.eof.load(Ordering::SeqCst)
            || (self.require_project_root && self.project.is_none() && !self.allow_home_root)
        {
            return Vec::new();
        }
        let cold: Vec<usize> = st
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.cold_probe && !s.fetching && !s.spawned && !s.from_cache && !s.not_installed
            })
            .map(|(i, _)| i)
            .collect();
        if !cold.is_empty() {
            st.cold_discovery_started = true;
        }
        cold
    }

    /// Probe cold-cache installed backends asynchronously (bounded to 2 workers),
    /// persisting discovered schemas to disk, emitting `list_changed`, and
    /// stopping probe-only children afterward so idle memory stays at zero.
    pub(super) fn start_cold_discovery(self: &Arc<Self>, cold: Vec<usize>) {
        if cold.is_empty() || self.closing.load(Ordering::SeqCst) || self.eof.load(Ordering::SeqCst)
        {
            return;
        }
        let workers = cold.len().min(2);
        let queue = Arc::new(Mutex::new(VecDeque::from(cold)));
        let mut started = 0usize;
        for w in 0..workers {
            let s = self.clone();
            let q = queue.clone();
            if self.spawn_tracked(&format!("cold-discover-{w}"), None, move || loop {
                if s.closing.load(Ordering::SeqCst) || s.eof.load(Ordering::SeqCst) {
                    break;
                }
                let next = lock(&q).pop_front();
                let Some(i) = next else { break };
                let generation = {
                    let mut st = lock(&s.state);
                    if s.closing.load(Ordering::SeqCst) || s.eof.load(Ordering::SeqCst) {
                        break;
                    }
                    let slot = &st.slots[i];
                    if slot.spawned || slot.from_cache || slot.fetching || slot.not_installed {
                        st.slots[i].cold_probe = false;
                        continue;
                    }
                    Self::begin_fetch(&mut st, i)
                };
                s.run_fetch(i, generation, true, true, None);
            }) {
                started += 1;
            }
        }
        if started == 0 {
            lock(&self.state).cold_discovery_started = false;
        }
    }

    /// Fetch one backend's tools (starting it first when asked) and fold
    /// the result into the catalog. Never called with the state lock held.
    pub(super) fn run_fetch(
        self: &Arc<Self>,
        i: usize,
        generation: u64,
        start_first: bool,
        probe_only: bool,
        dynamic_root: Option<PathBuf>,
    ) {
        let primary = self.backends()[i].clone();
        let bname = primary.name();
        let use_dynamic_fetch = dynamic_root.is_some();
        let mut dyn_lease: Option<router::PoolLease> = None;
        let b: Arc<dyn Backend> = if let Some(ref root) = dynamic_root {
            let sink = self
                .event_sink
                .get()
                .cloned()
                .unwrap_or_else(|| Arc::new(|_: &str, _: BackendEvent| {}));
            match self.dynamic_pool.checkout(&self.cfg, root, bname, sink) {
                Ok(lease) => {
                    let backend = lease.backend().clone();
                    dyn_lease = Some(lease);
                    backend
                }
                Err(why) => {
                    let mut st = lock(&self.state);
                    if st.slots[i].generation == generation {
                        let slot = &mut st.slots[i];
                        slot.settled = true;
                        slot.fetching = false;
                        slot.cold_probe = false;
                        slot.error = Some(why);
                        self.state_cv.notify_all();
                    }
                    return;
                }
            }
        } else {
            // Wait if idle_reap_loop is currently shutting down this primary slot.
            let mut st = lock(&self.state);
            while st.slots[i].reaping {
                st = self.state_cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            drop(st);
            primary.clone()
        };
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
        drop(dyn_lease);
        match res {
            Ok(mut tools) => {
                // Sanitize every string leaf (`title`, `description`, `inputSchema`, etc.)
                // in live backend `tools/list` definitions against 14-tag prompt sentinels
                // and `<stored-data>` breakouts before caching or publishing.
                for tool in &mut tools {
                    schema_cache::sanitize_json_strings(tool);
                }
                // Persist offered tools & disk schema cache before publishing
                // `list_changed`, with no state lock held during disk I/O.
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
                let cache_write = {
                    let st = lock(&self.state);
                    if st.slots[i].generation != generation {
                        return;
                    }
                    self.effective_cache_dir()
                        .zip(st.slots[i].cache_binary.clone())
                        .zip(st.slots[i].cache_key.clone())
                };
                if let Some(((dir, bin), key)) = cache_write {
                    if let Err(e) = schema_cache::save(&dir, b.name(), &bin, &key, &tools) {
                        log(&e);
                    }
                }
                // For background cold-cache discovery probes where no tool call
                // asked to keep the process alive, stop the child BEFORE clearing
                // `fetching` and publishing tools so no `call_backend` can race
                // with `b.shutdown()`.
                let should_reap = {
                    let st = lock(&self.state);
                    if st.slots[i].generation != generation {
                        return;
                    }
                    !use_dynamic_fetch
                        && probe_only
                        && !st.slots[i].keep_alive
                        && st.slots[i].in_use == 0
                        && self.jobs.open_of(i).is_empty()
                        && !st.slots[i].dirty
                        && !self.closing.load(Ordering::SeqCst)
                };
                if should_reap {
                    b.shutdown();
                }
                let mut st = lock(&self.state);
                if st.slots[i].generation != generation {
                    return;
                }
                let slot = &mut st.slots[i];
                slot.settled = true;
                slot.fetching = false;
                slot.cold_probe = false;
                let dirty = std::mem::take(&mut slot.dirty);
                slot.tools = tools;
                if should_reap || use_dynamic_fetch {
                    slot.spawned = false;
                    slot.from_cache = true;
                    slot.last_used = None;
                    slot.exited = None;
                } else {
                    slot.spawned = true;
                    slot.from_cache = false;
                    slot.last_used = Some(Instant::now());
                }
                slot.error = None;
                slot.failures = 0;
                slot.retry_at = None;
                if !should_reap
                    && !use_dynamic_fetch
                    && dirty
                    && !self.closing.load(Ordering::SeqCst)
                {
                    self.spawn_fetch(&mut st, i, false, "refetch");
                }
                self.rebuild_and_notify(&mut st);
                self.state_cv.notify_all();
            }
            Err(e) => {
                let mut st = lock(&self.state);
                if st.slots[i].generation != generation {
                    return;
                }
                let slot = &mut st.slots[i];
                slot.settled = true;
                slot.fetching = false;
                slot.cold_probe = false;
                let _ = std::mem::take(&mut slot.dirty);
                let msg = match e {
                    CallError::Unavailable(s) | CallError::Timeout(s) => s,
                    other => other.to_string(),
                };
                log(&format!("backend {:?}: {msg}", b.name()));
                slot.error = Some(msg);
                slot.failures += 1;
                slot.retry_at = Some(Instant::now() + backoff(slot.failures));
                self.rebuild_and_notify(&mut st);
                self.state_cv.notify_all();
            }
        }
    }
}
