use super::*;

impl Config {
    /// Everything to hide in one backend: its own trims, then every
    /// ownership entry that names it, in table order, without repeats.
    pub fn disabled_in(&self, backend: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut push = |s: &str| {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(s)) {
                out.push(s.to_string());
            }
        };
        if let Some(b) = self.backend(backend) {
            for t in &b.disable {
                push(&t.what);
            }
        }
        if let Some(trims) = self
            .profiles
            .get(&self.profile)
            .and_then(|p| p.get(backend))
        {
            for t in trims {
                push(&t.what);
            }
        }
        for o in &self.ownership {
            if let Some(list) = o.disable.get(backend) {
                for s in list {
                    push(s);
                }
            }
        }
        out
    }

    /// The environment for a backend's process: its `env`, plus its
    /// `disable_env` set to the computed list (when there is one).
    pub fn backend_env(&self, backend: &str) -> Vec<(String, String)> {
        let Some(b) = self.backend(backend) else {
            return Vec::new();
        };
        let mut env = b.env.clone();
        let disabled = self.disabled_in(backend);
        if !b.disable_env.is_empty() && !disabled.is_empty() {
            env.retain(|(k, _)| k != &b.disable_env);
            env.push((b.disable_env.clone(), disabled.join(",")));
        }
        env
    }

    /// The store folder of `backend` for the project at `root`, when its
    /// `storage` setting places it outside the project.
    pub fn storage_dir(&self, backend: &str, root: &Path) -> Option<PathBuf> {
        let st = self.backend(backend)?.storage.as_ref()?;
        crate::storage::store_dir(st.kind, root, backend)
    }

    /// The backend as started for the project at `root`, with its extra
    /// environment: [`Config::backend_env`], plus its store folder through
    /// its `storage` variable, or its `storage` flag appended to `args`.
    ///
    /// Every server also gets every other backend's store variable (so
    /// Adsertio resolves `trammel:` and `chisel:` evidence in the stores
    /// the harness keeps outside the project), `MEM_HARNESS=1`, and
    /// `MEM_HARNESS_TOOL_PREFIX` (see [`Config::tool_prefix`]).
    pub fn launch(&self, spec: &BackendSpec, root: &Path) -> (BackendSpec, Vec<(String, String)>) {
        let mut spec = spec.clone();
        let mut env = self.backend_env(&spec.name);
        let put = |env: &mut Vec<(String, String)>, k: String, v: String| {
            env.retain(|(ek, _)| ek != &k);
            env.push((k, v));
        };
        for (k, v) in self.storage_env(root) {
            put(&mut env, k, v);
        }
        if let (Some(st), Some(dir)) = (spec.storage.clone(), self.storage_dir(&spec.name, root)) {
            if st.env.is_empty() {
                spec.args.push(st.arg);
                spec.args.push(dir.to_string_lossy().into_owned());
            }
        }
        for (k, v) in self.harness_env(&spec.name) {
            put(&mut env, k, v);
        }
        if let Some((k, v)) = self.seal_put_env(&spec.name, &env, root) {
            put(&mut env, k, v);
        }
        (spec, env)
    }

    /// The hub's allow-list with `seal_put` added, when the project's own
    /// `AGENTS.md` `agent-tools` block gives the hub an allow-list
    /// (`coordinationhub: tools ...`) that leaves the seals group out and
    /// the harness's seal feed is on (the hub's `seals` group and
    /// `seal_put` are not in [`Config::disabled_in`]). A field report: such
    /// a line, written before the hub had a seals group, switched
    /// `seal_put` off and every Libellus and Relatum write of a session went
    /// unsealed. The variable wins over the file per key, so the rest of
    /// the project's list stands. `None` when the backend is not the hub,
    /// its environment already sets the variable, or nothing is missing.
    pub fn seal_put_env(
        &self,
        backend: &str,
        env: &[(String, String)],
        root: &Path,
    ) -> Option<(String, String)> {
        self.seal_put_env_with_proc(
            backend,
            env,
            root,
            std::env::var(SEAL_HUB_TOOLS_ENV).ok().as_deref(),
        )
    }

    /// [`seal_put_env`] taking an explicit process-env `COORDINATIONHUB_TOOLS`
    /// value so user-set groups are preserved (with `seal_put` appended if
    /// missing) instead of clobbered by `AGENTS.md`.
    pub fn seal_put_env_with_proc(
        &self,
        backend: &str,
        env: &[(String, String)],
        root: &Path,
        proc_val: Option<&str>,
    ) -> Option<(String, String)> {
        if backend != SEAL_HUB
            || env
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(SEAL_HUB_TOOLS_ENV))
        {
            return None;
        }
        let off = self.disabled_in(backend);
        if off
            .iter()
            .any(|d| d.eq_ignore_ascii_case("seals") || d.eq_ignore_ascii_case(SEAL_PUT))
        {
            return None;
        }
        if let Some(raw) = proc_val.map(str::trim).filter(|s| !s.is_empty()) {
            let mut words: Vec<String> = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if words.iter().any(|n| {
                n.eq_ignore_ascii_case("all")
                    || n.eq_ignore_ascii_case("seals")
                    || n.eq_ignore_ascii_case(SEAL_PUT)
            }) {
                return None;
            }
            words.push(SEAL_PUT.to_string());
            return Some((SEAL_HUB_TOOLS_ENV.to_string(), words.join(",")));
        }
        let md = crate::agents_md::read(root)?;
        let list = crate::agents_md::allow_list(&md, SEAL_HUB_AGENTS_NAME)?;
        if list
            .iter()
            .any(|n| n == "all" || n == "seals" || n == SEAL_PUT)
        {
            return None;
        }
        let mut words = list;
        words.push(SEAL_PUT.to_string());
        Some((SEAL_HUB_TOOLS_ENV.to_string(), words.join(",")))
    }

    /// The two variables of contract C3 for a backend: `MEM_HARNESS=1`
    /// and, when its exposed names are a plain prefix plus its own names,
    /// `MEM_HARNESS_TOOL_PREFIX`.
    pub fn harness_env(&self, backend: &str) -> Vec<(String, String)> {
        let mut env = vec![("MEM_HARNESS".to_string(), "1".to_string())];
        if let Some(p) = self.tool_prefix(backend) {
            env.push(("MEM_HARNESS_TOOL_PREFIX".to_string(), p));
        }
        env
    }

    /// What the agent sees a backend's tool `X` as, minus `X`: `<name>_`
    /// with no `strip_prefix`, empty when `strip_prefix` is `<name>_`
    /// (`relatum_get` stays `relatum_get`). `None` when the exposed name
    /// is not a prefix plus the tool's own name (a `strip_prefix` that is
    /// not `<name>_`), or the backend is unknown.
    pub fn tool_prefix(&self, backend: &str) -> Option<String> {
        let b = self.backend(backend)?;
        let own = format!("{}_", b.name);
        if b.strip_prefix.is_empty() {
            Some(own)
        } else if b.strip_prefix == own {
            Some(String::new())
        } else {
            None
        }
    }

    /// The backend whose CLI is `program` (the program of its `ready`
    /// command, compared by file name without extension).
    pub fn backend_of_cli(&self, program: &str) -> Option<&BackendSpec> {
        let stem = |p: &str| {
            Path::new(p)
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default()
        };
        let want = stem(program);
        if want.is_empty() {
            return None;
        }
        self.backends.iter().find(|b| {
            b.ready
                .as_ref()
                .and_then(|r| r.command.first())
                .is_some_and(|c| stem(c) == want)
        })
    }

    /// The extra environment of a command the harness runs itself (a brief
    /// section, a store's `init`, a `ready` check): every store variable,
    /// `MEM_HARNESS=1`, and the tool prefix of the backend whose CLI it is.
    pub fn command_env(&self, program: &str, root: &Path) -> Vec<(String, String)> {
        let mut env = self.storage_env(root);
        match self.backend_of_cli(program) {
            Some(b) => env.extend(self.harness_env(&b.name)),
            None => env.push(("MEM_HARNESS".to_string(), "1".to_string())),
        }
        env
    }

    /// The store variables of every backend that takes one, for commands
    /// the harness runs itself (the brief's `chisel issues`), so they read
    /// the same stores as the servers.
    pub fn storage_env(&self, root: &Path) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for b in &self.backends {
            let Some(st) = b.storage.as_ref().filter(|st| !st.env.is_empty()) else {
                continue;
            };
            let Some(dir) = self.storage_dir(&b.name, root) else {
                continue;
            };
            out.push((st.env.clone(), dir.to_string_lossy().into_owned()));
            if b.name == "legatus" {
                out.push((
                    "LEGATUS_RUNS_FILE".to_string(),
                    dir.join("runs.jsonl").to_string_lossy().into_owned(),
                ));
                out.push((
                    "VIGIL_GROUPS_FILE".to_string(),
                    dir.join("vigil-groups.jsonl")
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
        }
        out
    }

    /// The name the proxy exposes for a backend's tool:
    /// `<backend>_<tool without strip_prefix>`.
    pub fn exposed_name(&self, backend: &str, tool: &str) -> String {
        let strip = self
            .backend(backend)
            .map(|b| b.strip_prefix.as_str())
            .unwrap_or("");
        let bare = if !strip.is_empty() {
            tool.strip_prefix(strip).unwrap_or(tool)
        } else {
            tool
        };
        format!("{backend}_{bare}")
    }

    /// Does the proxy show `backend`'s tool `own` (the name the backend
    /// lists)? A pattern may match that name or the name after
    /// `strip_prefix` (`attach` for Adsertio's `adsertio_attach`).
    pub fn tool_visible(&self, backend: &str, own: &str) -> bool {
        let Some(b) = self.backend(backend) else {
            return true;
        };
        let stripped = if b.strip_prefix.is_empty() {
            own
        } else {
            own.strip_prefix(b.strip_prefix.as_str()).unwrap_or(own)
        };
        let hit = |p: &String| glob(p, own) || glob(p, stripped);
        if b.hide_tools.iter().any(hit) {
            return false;
        }
        b.only_tools.is_empty() || b.only_tools.iter().any(hit)
    }

    /// Is `exposed` in the tool list Claude Code shows: on the short list,
    /// or one of the harness's own `harness_*` tools (always listed).
    pub fn in_tool_list(&self, exposed: &str) -> bool {
        exposed.starts_with("harness_") || self.short_listed(exposed)
    }

    /// With a short list (`listed_tools`), one line naming the tools of
    /// `named` it hides and how to reach them; `None` when every one is
    /// listed. Texts that name tools (role cards, the first-edit hint,
    /// `harness_template`) end with it, so no agent calls a tool it was
    /// never shown.
    pub fn unlisted_line(&self, named: &[String]) -> Option<String> {
        let hidden: Vec<&str> = named
            .iter()
            .map(String::as_str)
            .filter(|t| !self.in_tool_list(t))
            .collect();
        (!hidden.is_empty()).then(|| {
            format!(
                "Not in your tool list, so run {} through harness_call {{tool, arguments}}: {}.",
                if hidden.len() == 1 { "it" } else { "them" },
                hidden.join(", ")
            )
        })
    }

    /// Is the exposed tool `exposed` on the short list? Always true when
    /// `listed_tools` is unset. Only names already exposed are asked, so a
    /// match never turns a tool on.
    pub fn short_listed(&self, exposed: &str) -> bool {
        match &self.listed_tools {
            None => true,
            Some(list) => list.iter().any(|e| listed_entry_matches(e, exposed)),
        }
    }

    /// Every program the hooks and `init` run, with what needs it.
    pub fn cli_commands(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut add = |cmd: &str, why: String| {
            if cmd.is_empty() {
                return;
            }
            match out.iter_mut().find(|(c, _)| c == cmd) {
                Some(slot) => slot.1 = format!("{}, {why}", slot.1),
                None => out.push((cmd.to_string(), why)),
            }
        };
        for s in &self.brief_sections {
            add(&s.command, format!("brief section {}", s.name));
        }
        for st in &self.stores {
            add(
                st.init.first().map(String::as_str).unwrap_or(""),
                format!("init of {}", st.tool),
            );
        }
        out
    }
}
