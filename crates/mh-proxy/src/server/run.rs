use super::*;

pub fn run<R: BufRead, W: Write + Send + 'static>(
    cfg: Config,
    natives: Vec<NativeTool>,
    make_backends: impl FnOnce(EventSink) -> Vec<Arc<dyn Backend>>,
    mut input: R,
    output: W,
    opts: Options,
) -> Result<(), String> {
    let mut native_defs = builtin_defs_for_host(&cfg, &opts.host_profile);
    native_defs.extend(
        natives
            .iter()
            .enumerate()
            .map(|(i, n)| (n.def.clone(), Target::Native(i))),
    );
    let mut order: Vec<String> = cfg.backends.iter().map(|b| b.name.clone()).collect();
    order.push("harness".into());
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let counts = Counts {
        id: format!("{now_ms}-{}", std::process::id()),
        started_at: inbox::utc_now(),
        by: order
            .iter()
            .map(|n| (n.clone(), (0, 0, BTreeMap::new())))
            .collect(),
        order,
        last_save: Instant::now(),
    };
    let shared = Arc::new(Shared {
        instructions: text::instructions_for_host(&cfg, &opts.host_profile),
        cfg,
        natives,
        native_defs,
        project: opts.project.clone(),
        data_dir: opts.data_dir.clone(),
        jobs: jobs::Table::default(),
        job_data_dirs: Mutex::new(HashMap::new()),
        inbox_lock: Mutex::new(()),
        counts: Mutex::new(counts),
        job_wait_s: opts.job_wait_s,
        job_poll: opts.job_poll,
        job_max: opts.job_max,
        usage_every: opts.usage_every,
        backends: OnceLock::new(),
        out: Mutex::new(Box::new(output)),
        state: Mutex::new(State::default()),
        state_cv: Condvar::new(),
        inflight: Mutex::new(HashMap::new()),
        active: Mutex::new(0),
        active_cv: Condvar::new(),
        pending_fetches: Mutex::new(0),
        pending_fetches_cv: Condvar::new(),
        started: Instant::now(),
        eof: AtomicBool::new(false),
        closing: AtomicBool::new(false),
        log_min: AtomicUsize::new(0),
        retry_timer: opts.retry_timer,
        lazy_spawn: opts.lazy_spawn,
        idle_reap_s: opts.idle_reap_s,
        host_profile: opts.host_profile,
        schema_cache_dir: opts.schema_cache_dir.clone(),
        allow_home_root: opts.allow_home_root,
        require_project_root: opts.require_project_root,
        dynamic_pool: router::DynamicPool::with_factory(opts.dynamic_factory.clone()),
        event_sink: OnceLock::new(),
        seal_stats: Mutex::new(seals::Stats::default()),
        faults: Mutex::new(
            opts.data_dir
                .as_deref()
                .and_then(faults::load)
                .unwrap_or_default(),
        ),
        feed_turn: Arc::new((Mutex::new(FeedQueue::default()), Condvar::new())),
    });

    let weak = Arc::downgrade(&shared);
    let sink: EventSink = Arc::new(move |name: &str, ev: BackendEvent| {
        if let Some(s) = weak.upgrade() {
            s.on_event(name, ev);
        }
    });
    let _ = shared.event_sink.set(sink.clone());
    let backends = make_backends(sink);
    let n = backends.len();
    let _ = shared.backends.set(backends);
    shared.save_usage(false);
    if shared.lazy_spawn {
        let cache_dir = shared.effective_cache_dir();
        let mut slots = vec![Slot::default(); n];
        for (i, b) in shared.backends().iter().enumerate() {
            let slot = &mut slots[i];
            slot.settled = true;
            if let Some(spec) = shared.cfg.backend(b.name()) {
                match schema_cache::compute_key(&shared.cfg, spec, shared.project.as_deref()) {
                    Some((bin, key)) => {
                        if let Some(tools) = cache_dir
                            .as_deref()
                            .and_then(|d| schema_cache::load(d, b.name(), &key))
                        {
                            slot.tools = tools;
                            slot.from_cache = true;
                        } else {
                            slot.cold_probe = true;
                        }
                        slot.cache_binary = Some(bin);
                        slot.cache_key = Some(key);
                    }
                    None => {
                        slot.not_installed = true;
                    }
                }
            }
        }
        let mut st = lock(&shared.state);
        st.slots = slots;
        shared.rebuild(&mut st);
    } else {
        {
            let mut st = lock(&shared.state);
            st.slots = vec![Slot::default(); n];
            shared.rebuild(&mut st);
        }
        for i in 0..n {
            let mut st = lock(&shared.state);
            shared.spawn_fetch(&mut st, i, true, "start");
        }
    }
    let retry = if n > 0 && shared.retry_timer {
        let s = shared.clone();
        thread::Builder::new()
            .name("mh-retry".into())
            .spawn(move || s.retry_loop())
            .map_err(|e| log(&format!("cannot start the retry timer: {e}")))
            .ok()
    } else {
        None
    };
    let reaper = if n > 0 && shared.lazy_spawn && shared.idle_reap_s > 0 {
        let s = shared.clone();
        thread::Builder::new()
            .name("mh-idle-reap".into())
            .spawn(move || s.idle_reap_loop())
            .map_err(|e| log(&format!("cannot start the idle reaper: {e}")))
            .ok()
    } else {
        None
    };

    let main_done = Arc::new(AtomicBool::new(false));
    let sigwatch = if mh_backend::shutdown_signal_installed() {
        let s = shared.clone();
        let done = main_done.clone();
        thread::Builder::new()
            .name("mh-sigwatch".into())
            .spawn(move || {
                loop {
                    if mh_backend::shutdown_requested() {
                        {
                            let _st = lock(&s.state);
                            s.closing.store(true, Ordering::SeqCst);
                            s.state_cv.notify_all();
                        }
                        for (_, _, token) in s.jobs.open() {
                            token.cancel();
                        }
                        s.dynamic_pool.shutdown_all();
                        let stoppers: Vec<_> = s
                            .backends()
                            .iter()
                            .cloned()
                            .filter_map(|b| thread::Builder::new().spawn(move || b.shutdown()).ok())
                            .collect();
                        for h in stoppers {
                            let _ = h.join();
                        }
                        s.save_usage(true);
                        // Give the main loop a brief window to notice EINTR/EOF
                        // and return cleanly; if stdin remains open (e.g. signal
                        // delivered to a worker thread), exit after all children
                        // have been cleanly shut down.
                        let wait_until = Instant::now() + Duration::from_millis(400);
                        while !done.load(Ordering::SeqCst) && Instant::now() < wait_until {
                            thread::sleep(Duration::from_millis(20));
                        }
                        if !done.load(Ordering::SeqCst) {
                            std::process::exit(0);
                        }
                        break;
                    }
                    let st = lock(&s.state);
                    if s.closing.load(Ordering::SeqCst) {
                        break;
                    }
                    let _ = s.state_cv.wait_timeout(st, Duration::from_millis(50));
                }
            })
            .map_err(|e| log(&format!("cannot start the signal watcher: {e}")))
            .ok()
    } else {
        None
    };

    let mut result = Ok(());
    let mut buf = Vec::new();
    loop {
        if mh_backend::shutdown_requested() {
            break;
        }
        match read_line_capped(&mut input, &mut buf, MAX_LINE) {
            Ok(Line::Eof) => break,
            Ok(Line::Read) => {}
            Ok(Line::TooLong) => {
                // Retain the 8 KiB prefix and preserve any valid top-level primitive `"id"` (`MR2-L-10`).
                let id = mh_json::find_id(&String::from_utf8_lossy(&buf)).unwrap_or(Value::Null);
                shared.send_error(
                    id,
                    INVALID_REQUEST,
                    format!("invalid request: message longer than {MAX_LINE} bytes; skipped"),
                    None,
                );
                continue;
            }
            Err(e) => {
                result = Err(format!("reading the client's input: {e}"));
                break;
            }
        }
        match std::str::from_utf8(&buf) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => shared.handle_line(line.trim()),
            Err(_) => shared.send_error(
                Value::Null,
                PARSE_ERROR,
                "parse error: invalid UTF-8".into(),
                None,
            ),
        }
    }

    // C1-CB-10: on normal stdin EOF (e.g. piped request batches), drain any
    // in-flight lazy `fetch_for_call` / facade fan-out calls BEFORE flipping
    // `closing = true` and stopping backends so cold-cache piped tool calls
    // finish and flush their replies cleanly.
    if result.is_ok() && !mh_backend::shutdown_requested() {
        shared.eof.store(true, Ordering::SeqCst);
        let fetch_deadline = Instant::now() + Duration::from_secs(5);
        let mut pending = lock(&shared.pending_fetches);
        while *pending > 0 {
            let now = Instant::now();
            if now >= fetch_deadline {
                break;
            }
            pending = shared
                .pending_fetches_cv
                .wait_timeout(pending, fetch_deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    // One deadline for both drains below.
    let deadline = Instant::now() + DRAIN_WAIT;
    {
        // Under the state lock, so no waiter can miss the wakeup.
        let _st = lock(&shared.state);
        shared.closing.store(true, Ordering::SeqCst);
        shared.state_cv.notify_all();
    }
    // Job watchers stop waiting; their jobs are recorded as lost below.
    for (_, _, token) in shared.jobs.open() {
        token.cancel();
    }
    if let Some(h) = retry {
        let _ = h.join();
    }
    if let Some(h) = reaper {
        let _ = h.join();
    }
    shared.dynamic_pool.shutdown_all();
    let stoppers: Vec<_> = shared
        .backends()
        .iter()
        .cloned()
        .filter_map(|b| thread::Builder::new().spawn(move || b.shutdown()).ok())
        .collect();
    for h in stoppers {
        let _ = h.join();
    }
    let mut active = lock(&shared.active);
    while *active > 0 {
        let now = Instant::now();
        if now >= deadline {
            log(&format!("{} call(s) still running at exit", *active));
            break;
        }
        active = shared
            .active_cv
            .wait_timeout(active, deadline - now)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    drop(active);
    // A fetch that passed its `closing` check just before shutdown began can
    // still start its backend after the stop above. Wait for running
    // fetches (until the same deadline), then stop every backend again;
    // stopping one that is not running does nothing.
    {
        let mut st = lock(&shared.state);
        while st.slots.iter().any(|s| s.fetching) {
            let now = Instant::now();
            if now >= deadline {
                log("a backend was still starting at exit");
                break;
            }
            st = shared
                .state_cv
                .wait_timeout(st, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
    for b in shared.backends().iter() {
        b.shutdown();
    }
    for (i, id, _) in shared.jobs.open() {
        shared.finish_job(
            i,
            &id,
            "lost",
            "the session ended before the job did; its server was stopped with it. Run it again if you still need it."
                .into(),
            None,
        );
    }
    shared.save_usage(true);
    main_done.store(true, Ordering::SeqCst);
    if let Some(h) = sigwatch {
        let _ = h.join();
    }
    result
}
