use super::*;

impl Shared {
    // ---- native helpers ----

    pub(super) fn string_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
        args.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("give {key} as a non-empty string"))
    }

    pub(super) fn run_ask(&self, args: &Value) -> Result<Value, String> {
        let q = Self::string_arg(args, "question")?;
        let hide_lead_only = mh_core::is_subagent_env();
        let (tools, listed): (HashMap<String, Value>, HashSet<String>) = {
            let st = lock(&self.state);
            (
                st.catalog
                    .tools
                    .iter()
                    .filter_map(|t| {
                        let name = t.get("name")?.as_str()?;
                        if hide_lead_only && mh_core::is_lead_only_tool(name) {
                            return None;
                        }
                        Some((name.to_string(), t.clone()))
                    })
                    .collect(),
                st.catalog
                    .listed_names
                    .iter()
                    .filter(|n| !(hide_lead_only && mh_core::is_lead_only_tool(n)))
                    .cloned()
                    .collect(),
            )
        };
        Ok(text::text_result(
            assist::ask(&self.cfg, &tools, &|n: &str| listed.contains(n), q).to_json(),
            false,
        ))
    }

    pub(super) fn run_facade(
        self: &Arc<Self>,
        target: &Target,
        args: &Value,
        token: &CancelToken,
    ) -> Reply {
        let route = match router::resolve_required_route(
            args,
            self.project.as_deref(),
            self.allow_home_root,
            self.require_project_root,
        ) {
            Ok(r) => r,
            Err(why) => return Reply::Result(text::text_result(why, true)),
        };
        let root_str = route
            .project_root
            .as_deref()
            .map(|p| p.to_string_lossy().into_owned());
        let rpc_invalid_request: std::cell::RefCell<Option<(i64, String, Option<Value>)>> =
            std::cell::RefCell::new(None);
        let invoker = |exposed: &str, call_args: Value| -> facade::CallOutcome {
            let target_opt = match self.resolve_or_recoverable(exposed) {
                Ok(t) => Some(t),
                Err(Some((bi, gen_n, busy))) => {
                    let dyn_root = (self.require_project_root && self.project.is_none())
                        .then(|| route.project_root.clone())
                        .flatten();
                    match self.fetch_for_call(bi, gen_n, busy, exposed, dyn_root, token) {
                        Found::Target(t) => Some(t),
                        _ => None,
                    }
                }
                Err(None) => None,
            };
            let Some(Target::Backend(bi, own_tool)) = target_opt else {
                // C1-CB-5: distinguish an installed backend that crashed or
                // failed startup/store initialization from an uninstalled or
                // disabled backend so callers see startup errors in `errors[]`.
                if let Some(owner_i) = self.owner_of(exposed) {
                    let (not_installed, err, exited, bname) = {
                        let st = lock(&self.state);
                        let slot = &st.slots[owner_i];
                        (
                            slot.not_installed,
                            slot.error.clone(),
                            slot.exited.clone(),
                            self.backends()[owner_i].name().to_string(),
                        )
                    };
                    if !not_installed {
                        if let Some(why) = err.or(exited) {
                            return facade::CallOutcome::Error(format!(
                                "{exposed} unavailable (backend {bname:?} startup/store error): {why}"
                            ));
                        }
                    }
                }
                return facade::CallOutcome::Skipped(format!(
                    "{exposed} not installed or disabled"
                ));
            };
            match self.call_backend(exposed, bi, &own_tool, call_args, None, token) {
                Reply::Result(v) if result_failed(&v) && !jobs::is_indexing_reply(&v) => {
                    facade::CallOutcome::Error(first_text(&v))
                }
                Reply::Result(v) => {
                    let body = jobs::payload(&v)
                        .unwrap_or_else(|| Value::obj(vec![("text", Value::str(first_text(&v)))]));
                    facade::CallOutcome::Ok(body)
                }
                Reply::Error(code, msg, data) => {
                    // MR2-L-10: propagate backend `-32600` (e.g. oversized line)
                    // as a JSON-RPC `-32600` error instead of burying it inside
                    // `errors[]` or `isError: true` result.
                    if code == INVALID_REQUEST && rpc_invalid_request.borrow().is_none() {
                        *rpc_invalid_request.borrow_mut() = Some((code, msg.clone(), data));
                    }
                    facade::CallOutcome::Error(msg)
                }
                Reply::None => facade::CallOutcome::Error("cancelled".into()),
            }
        };
        let res = match target {
            Target::CodeImpact => {
                facade::code_impact::run(args, root_str.as_deref(), route.allow_home_root, &invoker)
            }
            Target::VerifyDiff => facade::verify_diff::run_with_cfg(
                &self.cfg,
                args,
                root_str.as_deref(),
                route.allow_home_root,
                &invoker,
            ),
            Target::Remember => {
                facade::remember::run(args, root_str.as_deref(), route.allow_home_root, &invoker)
            }
            Target::Recall => {
                facade::recall::run(args, root_str.as_deref(), route.allow_home_root, &invoker)
            }
            _ => Err("internal error: unexpected facade target".into()),
        };
        if let Some((code, msg, data)) = rpc_invalid_request.into_inner() {
            return Reply::Error(code, msg, data);
        }
        match res {
            Ok(body) => Reply::Result(text::text_result(body.to_json(), false)),
            Err(why) => Reply::Result(text::text_result(why, true)),
        }
    }

    pub(super) fn run_template(&self, args: &Value) -> Result<Value, String> {
        let kind = Self::string_arg(args, "kind")?;
        let route =
            router::resolve_call_route(args, self.project.as_deref(), self.allow_home_root)?;
        let eff_project = route.project_root.as_deref();
        let eff_data_dir = self.effective_data_dir(eff_project);
        let mut domain_packs: Vec<String> = args
            .get("domain_packs")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| {
                        let cleaned = mh_core::velum::fence::defang_stored_data(
                            &mh_core::velum::fence::defang_prompt_sentinels(s),
                        );
                        let single: String = cleaned
                            .chars()
                            .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
                            .collect();
                        mh_core::text::summary(single.trim(), 128)
                    })
                    .filter(|s| !s.is_empty())
                    .take(16)
                    .collect()
            })
            .unwrap_or_default();
        // Idea 1.2: when the repo has `specs/` or `.sigillum/spec-lock.manifest`,
        // auto-include `_shared/rattle-verification-laws` for builder/runner/critic/council cards.
        if matches!(
            kind,
            "builder"
                | "runner"
                | "critic"
                | "reviewer"
                | "verify_tracer"
                | "verify_breaker"
                | "verify_simplifier"
        ) {
            if let Some(proj) = eff_project {
                let has_specs = proj.join("specs").is_dir()
                    || mh_hooks::protect::spec_lock_summary(proj).configured;
                if has_specs
                    && !domain_packs
                        .iter()
                        .any(|p| p.contains("rattle-verification-laws"))
                {
                    domain_packs.push("_shared/rattle-verification-laws".to_string());
                }
            }
        }
        let inline_vc = args
            .get("verification_contract")
            .and_then(mh_core::contract::VerificationContract::from_value);
        let contract = inline_vc.or_else(|| {
            eff_project.and_then(|p| {
                mh_hooks::gates::load_verification_contract(p, eff_data_dir.as_deref(), None)
            })
        });
        let on: HashSet<String> = lock(&self.state).catalog.targets.keys().cloned().collect();
        let mut text = assist::template_composed(
            &self.cfg,
            &|t: &str| on.contains(t),
            kind,
            &domain_packs,
            contract.as_ref(),
        )?;
        if self.cfg.brief.praxis_mode != "off" && on.contains("praxis_select") {
            if let Some(project) = eff_project {
                if let Some(sec) = mh_hooks::praxis::template_section(&self.cfg, project, kind) {
                    text.push_str("\n\n");
                    text.push_str(&sec);
                }
            }
        }
        Ok(text::text_result(text, false))
    }

    pub(super) fn run_lint(&self, args: &Value) -> Result<Value, String> {
        let brief = Self::string_arg(args, "text")?;
        let route = router::resolve_required_route(
            args,
            self.project.as_deref(),
            self.allow_home_root,
            self.require_project_root,
        )?;
        let root = match route.project_root {
            Some(p) => p,
            None => {
                let cwd = std::env::current_dir()
                    .map_err(|_| "no project folder to find the brief's files in".to_string())?;
                mh_core::project::validate_project_root(&cwd, route.allow_home_root)?
            }
        };
        Ok(text::text_result(
            assist::lint_brief(&self.cfg, &root, brief).to_json(),
            false,
        ))
    }

    /// A failed call of a store tool whose store is missing (an older tool
    /// that does not create it on first write): name `harness_init`.
    pub(super) fn add_init_hint(
        &self,
        eff_project: Option<&Path>,
        backend: &str,
        name: &str,
        v: &mut Value,
    ) {
        let Some(project) = eff_project else { return };
        let Some(st) = self.cfg.stores.iter().find(|s| s.tool == backend) else {
            return;
        };
        if mh_hooks::stores::state(project, st) != mh_hooks::stores::State::Absent {
            return;
        }
        if let Some(Value::Array(items)) = v.get_mut("content") {
            items.push(Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(text::needs_init(name, &st.dir))),
            ]));
        }
    }

    /// The -32602 message for a name not in the catalog, with hints.
    pub(super) fn unknown_tool(&self, name: &str) -> String {
        let shown = mh_core::text::summary(name, 256);
        let mut msg = format!("unknown tool {shown:?}");
        let mut prefixes: Vec<&str> = self.backends().iter().map(|b| b.name()).collect();
        prefixes.push("harness");
        let st = lock(&self.state);
        let similar = st.catalog.similar(name, &prefixes);
        if !similar.is_empty() {
            let list: Vec<String> = similar.iter().map(|s| format!("{s:?}")).collect();
            msg.push_str(&format!("; a similar tool exists: {}", list.join(", ")));
        }
        // Is it under a backend that failed, or hidden by the ownership table?
        let owner = self
            .backends()
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                name.strip_prefix(b.name())
                    .and_then(|r| r.strip_prefix('_'))
                    .map(|r| (i, b.name(), r))
            })
            .max_by_key(|(_, b, _)| b.len());
        if let Some((i, bname, rest)) = owner {
            let slot = &st.slots[i];
            if !slot.settled {
                msg.push_str(&format!(
                    "; backend {bname:?} is still starting, list tools again shortly"
                ));
            } else if let Some(err) = &slot.error {
                msg.push_str(&format!(
                    "; backend {bname:?} failed: {err} (see harness_status)"
                ));
            }
            for o in &self.cfg.ownership {
                if let Some(list) = o.disable.get(bname) {
                    if list.iter().any(|t| t == rest) {
                        msg.push_str(&format!(
                            "; it is disabled in {bname} because {:?} is owned by {}",
                            o.feature, o.owner
                        ));
                    }
                }
            }
        }
        msg
    }

    pub(super) fn status_json(&self, args: &Value) -> Result<Value, String> {
        let verbose = args
            .get("verbose")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let route =
            router::resolve_call_route(args, self.project.as_deref(), self.allow_home_root)?;
        let host_profile = args
            .get("host")
            .and_then(Value::as_str)
            .and_then(HostKind::parse)
            .map(|k| HostProfile::for_host(k, self.cfg.brief.shared_worktree_locks))
            .unwrap_or(self.host_profile);

        // Run before taking any lock: each check may take its time limit.
        let readiness = match route.project_root.as_deref() {
            Some(root) => mh_hooks::ready::check(&self.cfg, root),
            None => Vec::new(),
        };
        let probatio_reviewer_tools: Vec<(String, String)> = readiness
            .iter()
            .find(|r| r.backend == "probatio")
            .map(|r| r.reviewer_tools.clone())
            .unwrap_or_default();
        let names: Vec<&str> = self.backends().iter().map(|b| b.name()).collect();
        let (slots, counts, hidden, ignored, read_only, listing) = {
            let st = lock(&self.state);
            let down: Vec<(String, String)> = names
                .iter()
                .zip(&st.slots)
                .filter_map(|(n, s)| {
                    if s.not_installed {
                        return Some((n.to_string(), "not installed".to_string()));
                    }
                    let why = if !s.settled {
                        "still starting".to_string()
                    } else {
                        s.error.clone()?
                    };
                    Some((n.to_string(), why))
                })
                .collect();
            let snaps: Vec<status::SlotSnapshot> = st
                .slots
                .iter()
                .map(|s| status::SlotSnapshot {
                    settled: s.settled,
                    spawned: s.spawned,
                    from_cache: s.from_cache,
                    not_installed: s.not_installed,
                    error: s.error.clone(),
                    exited: s.exited.clone(),
                })
                .collect();
            (
                snaps,
                st.catalog.counts.clone(),
                st.catalog.hidden.clone(),
                st.catalog.ignored_disable.clone(),
                st.catalog.read_only_with_reviewer_tools(
                    &self.cfg,
                    &names,
                    &probatio_reviewer_tools,
                ),
                st.catalog.listing_value(&self.cfg, &down),
            )
        };
        let calls_by_backend: BTreeMap<String, u64> = {
            let c = lock(&self.counts);
            c.by.iter().map(|(k, (n, _, _))| (k.clone(), *n)).collect()
        };
        let failures_total: u64 = lock(&self.faults).backends.iter().map(|b| b.errors).sum();
        let ready_save_dir = route.project_root.as_deref().and_then(|r| {
            if self
                .project
                .as_deref()
                .is_some_and(|p| router::same_root(p, r))
            {
                self.data_dir.clone().or_else(|| inbox::harness_dir(r))
            } else {
                inbox::harness_dir(r)
            }
        });
        let data_dir = ready_save_dir.clone().or_else(|| self.data_dir.clone());
        if !readiness.is_empty() {
            if let Some(dir) = ready_save_dir.as_deref() {
                mh_hooks::start::save_ready(dir, &readiness);
            }
        }
        Ok(status::build_status(status::StatusInput {
            cfg: &self.cfg,
            host_profile,
            project: route.project_root.as_deref(),
            data_dir: data_dir.as_deref(),
            backends: self.backends(),
            slots: &slots,
            counts: &counts,
            hidden: &hidden,
            ignored_disable: &ignored,
            read_only: &read_only,
            listing,
            jobs: self.jobs.listing(),
            usage_json: self.usage_json(),
            calls_by_backend: &calls_by_backend,
            seal_feed: lock(&self.seal_stats).to_value(),
            failures_json: self.failures_json(),
            failures_total,
            native_tools: self.native_defs.len(),
            readiness: &readiness,
            verbose,
        }))
    }
}
