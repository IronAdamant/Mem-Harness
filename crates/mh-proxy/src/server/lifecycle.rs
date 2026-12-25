use super::*;

impl Shared {
    /// Retries failed backends with backoff, [`AUTO_RETRIES`] times in a
    /// row each, so a backend whose first start failed (a slow first launch,
    /// say) comes back and the client gets `list_changed`. Ends on shutdown.
    pub(super) fn retry_loop(self: &Arc<Self>) {
        let mut st = lock(&self.state);
        loop {
            if self.closing.load(Ordering::SeqCst) {
                return;
            }
            let now = Instant::now();
            let mut next: Option<Instant> = None;
            for i in 0..st.slots.len() {
                let slot = &st.slots[i];
                if !slot.failed() || slot.fetching || slot.failures > AUTO_RETRIES {
                    continue;
                }
                let Some(at) = slot.retry_at else { continue };
                let at = if at <= now {
                    self.spawn_fetch(&mut st, i, true, "retry");
                    // A thread that could not be spawned set a new retry time.
                    let slot = &st.slots[i];
                    match slot.retry_at {
                        Some(at) if !slot.fetching => at,
                        _ => continue,
                    }
                } else {
                    at
                };
                next = Some(next.map_or(at, |n| n.min(at)));
            }
            st = match next {
                Some(at) => {
                    self.state_cv
                        .wait_timeout(st, at.saturating_duration_since(Instant::now()))
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => self.state_cv.wait(st).unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    /// On `tools/list`: start a fetch of every failed backend whose backoff
    /// has passed; a success sends `list_changed`.
    pub(super) fn retry_failed(self: &Arc<Self>, st: &mut State) {
        if self.closing.load(Ordering::SeqCst) {
            return;
        }
        let now = Instant::now();
        for i in 0..st.slots.len() {
            let slot = &st.slots[i];
            if slot.failed() && !slot.fetching && slot.retry_at.is_none_or(|at| at <= now) {
                self.spawn_fetch(st, i, true, "retry");
            }
        }
    }

    /// The backend a name falls under by its `<backend>_` prefix (the
    /// longest match).
    pub(super) fn owner_of(&self, name: &str) -> Option<usize> {
        self.backends()
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                name.strip_prefix(b.name())
                    .is_some_and(|r| r.starts_with('_'))
            })
            .max_by_key(|(_, b)| b.name().len())
            .map(|(i, _)| i)
    }

    /// Atomically acquire a primary-backend call lease, waiting if
    /// `idle_reap_loop` is currently shutting down that slot.
    pub(super) fn acquire_primary_lease(self: &Arc<Self>, i: usize) -> PrimaryLease {
        let mut st = lock(&self.state);
        while st.slots[i].reaping {
            st = self.state_cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        st.slots[i].in_use += 1;
        st.slots[i].keep_alive = true;
        st.slots[i].last_used = Some(Instant::now());
        PrimaryLease {
            shared: self.clone(),
            idx: i,
        }
    }

    /// Periodically shut down spawned backends that have been idle longer than
    /// `idle_reap_s` with zero active leases (`in_use == 0`), no open jobs, and
    /// no active fetch, keeping their schemas in the catalog so the next call
    /// re-spawns them lazily without any TOCTOU window.
    pub(super) fn idle_reap_loop(self: &Arc<Self>) {
        let idle_limit = Duration::from_secs(self.idle_reap_s.max(1));
        let tick = idle_limit.min(Duration::from_secs(30));
        loop {
            {
                let mut st = lock(&self.state);
                if self.closing.load(Ordering::SeqCst) {
                    return;
                }
                st = self
                    .state_cv
                    .wait_timeout(st, tick)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                if self.closing.load(Ordering::SeqCst) {
                    return;
                }
            }
            let now = Instant::now();
            let mut active_names: HashSet<String> = HashSet::new();
            let mut to_stop_primary: Vec<(usize, Arc<dyn Backend>)> = Vec::new();
            {
                let mut st = lock(&self.state);
                for (i, b) in self.backends().iter().enumerate() {
                    let slot = &mut st.slots[i];
                    if slot.in_use > 0
                        || slot.fetching
                        || slot.reaping
                        || !self.jobs.open_of(i).is_empty()
                    {
                        active_names.insert(b.name().to_string());
                        continue;
                    }
                    if slot.spawned
                        && slot
                            .last_used
                            .is_some_and(|t| now.saturating_duration_since(t) >= idle_limit)
                    {
                        slot.reaping = true;
                        slot.spawned = false;
                        slot.keep_alive = false;
                        slot.last_used = None;
                        to_stop_primary.push((i, b.clone()));
                    }
                }
            }
            for (i, b) in to_stop_primary {
                b.shutdown();
                let mut st = lock(&self.state);
                st.slots[i].reaping = false;
                self.state_cv.notify_all();
            }
            for b in self.dynamic_pool.reap_idle(idle_limit, &active_names) {
                b.shutdown();
            }
        }
    }

    /// Atomically resolve `name` in the live catalog OR determine whether its
    /// owning backend is still starting, failed, or installed-but-not-yet-lazy-fetched
    /// under a single `state` lock, eliminating the TOCTOU window where a
    /// concurrent startup/background fetch finishes between catalog lookup and
    /// recoverability inspection (`#537`).
    pub(super) fn resolve_or_recoverable(
        &self,
        name: &str,
    ) -> Result<Target, Option<(usize, u64, bool)>> {
        let st = lock(&self.state);
        if let Some(t) = st.catalog.targets.get(name) {
            return Ok(t.clone());
        }
        let Some(i) = self.owner_of(name) else {
            return Err(None);
        };
        let slot = &st.slots[i];
        if slot.not_installed {
            return Err(None);
        }
        let busy = !slot.settled || slot.fetching;
        let lazy_cold = self.lazy_spawn && !slot.spawned && !slot.from_cache;
        Err((busy || slot.error.is_some() || lazy_cold).then_some((i, slot.generation, busy)))
    }

    /// For a call to a name under backend `i` that is not in the catalog
    /// (when it arrived, the slot had `generation`, and `busy` said whether
    /// a fetch was running): wait for running fetches; when none has run
    /// since the call arrived and the backend is failed, fetch (starting
    /// it) once; then look the name up again. A call that waited on a
    /// fetch takes that fetch's result. All of it within one deadline; it
    /// stops when the call is cancelled.
    pub(super) fn fetch_for_call(
        self: &Arc<Self>,
        i: usize,
        generation: u64,
        busy: bool,
        name: &str,
        dynamic_root: Option<PathBuf>,
        token: &CancelToken,
    ) -> Found {
        let deadline = Instant::now() + CALL_FETCH_WAIT;
        let mut fetched = busy;
        let mut st = lock(&self.state);
        loop {
            if let Some(t) = st.catalog.targets.get(name) {
                return Found::Target(t.clone());
            }
            if token.is_cancelled() {
                return Found::Cancelled;
            }
            let now = Instant::now();
            if self.closing.load(Ordering::SeqCst) || now >= deadline {
                return Found::Unknown;
            }
            let slot = &st.slots[i];
            if slot.fetching || !slot.settled {
                st.slots[i].keep_alive = true;
                st = self
                    .state_cv
                    .wait_timeout(st, deadline - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            }
            // Up and the tool is not there, or a fetch ran since the call
            // arrived and its result stands: nothing more to fetch.
            let needs_lazy_fetch =
                self.lazy_spawn && !slot.not_installed && !slot.spawned && !slot.from_cache;
            if (slot.error.is_none() && !needs_lazy_fetch)
                || fetched
                || slot.generation != generation
            {
                return Found::Unknown;
            }
            fetched = true;
            st.slots[i].keep_alive = true;
            st.slots[i].cold_probe = false;
            // On its own thread, so this call waits on it like any other
            // and a cancel ends the wait at once (starting a backend can
            // take its whole handshake limit). A newer fetch may supersede
            // this one; the loop waits for that too.
            self.spawn_fetch_in(&mut st, i, true, "call", dynamic_root.clone());
        }
    }
}
