# Mem-Harness — Agent Contract (`AGENTS.md`)

Mem-Harness (`v0.14.0`) is the **orchestration proxy, lifecycle hook host, single-owner deduplicator, and hard enforcement gatekeeper** of the IronAdamant suite. It fronts all **nineteen std-only** Rust tools (14 core: `stele`, `wikifier`, `chisel`, `trammel`, `probatio`, `hub`, `relatum`, `libellus`, `adsertio`, `sigillum`, `vigil`, `mnema`, `atlas`, `praxis`, plus 5 optional Phase 5: `certum`, `limes`, `bilanx`, `fabrica`, and lead-only `legatus`, sharing embedded `Velum v0.3.6`) as one stdio MCP server (`mem-harness mcp [--host agy|claude|generic]`) and one set of native lifecycle hooks (`mem-harness hook [--host claude|agy] <event>`) for Claude Code and Antigravity (AGY).

Read [DESIGN.md](DESIGN.md) for historical design rationale and [README.md](README.md) for user setup and reference.

---

## Workspace Architecture Map (8 Internal Crates)

| Crate | Responsibility & Key Modules |
| --- | --- |
| `crates/mh-json` | Strict, zero-dep JSON `Value`, parser, and serializer preserving raw number text for exact JSON-RPC ID and argument passthrough |
| `crates/mh-sys` | **Sole `unsafe` crate**: OS process groups (`signal_group`, `signal`), Linux `PR_SET_PDEATHSIG`/subreaper, descendant enumeration, Windows kill-on-close Job Objects and non-inherited stdio handles, `file_id.rs` (OS file identity for hard links + `os_home_dir` from OS user profile) |
| `crates/mh-core` | `default-harness.json` (embedded), `config/` (3-layer config, 18 ownership bindings, `ROLE_KERNELS`, `COUNCIL_TEMPLATES`, 18-tool `CURATED_LISTED_TOOLS` + `curated_extras`, `idle_reap_s`, `brief.shared_worktree_locks`), `host_profile.rs` (`HostKind`, `HostProfile`, lead-only `legatus_*` / `harness_measure`), `velum/` (embedded `Velum v0.3.6` subset: `crypto`, `fence`, `unicode*`, `root`, `health`, `compact`, `git_config`, `git_union`, `json*`, `stamp`, verified by `velum embed-check`), `contract.rs` (5-state `tool_ledger`, `HealthState`, `VerificationContract` `R0..R3`, `council_rollup`), `suite_bin.rs`, `redact*.rs`, `identity.rs`, `project.rs` (dynamic git root, `$HOME`/fs-root refusal, `~/.mem-harness/bin` discovery), `storage.rs`, `inbox.rs`, `usage.rs`, `offered.rs`, `text.rs` |
| `crates/mh-backend` | `Backend` trait, `stdio.rs` (`StdioBackend` spawning/supervising child MCP servers with computed `*_DISABLE` and store envs), `bin/mh-fake-mcp.rs` test double |
| `crates/mh-adapters` | Direct read-only native readers (`relatum.rs` for `.swarmnotes/` rules and seal-open verification) |
| `crates/mh-hooks` | `hook.rs`, `agy.rs` (AGY protojson, `$HOME`-skipping multi-workspace root selection, `PostCompact` `<800`-token brief injection, `vigil hook --host agy` forwarding), `warm.rs` (detached non-blocking `--warm`), `protect/` (`spec_lock.rs` `.sigillum/spec-lock.manifest`, ancestor-dir rename/delete ban, human-only CLI guards, 8.3/NTFS ADS/hardlink), `verdict/` (`runner_gate.rs` `chisel_runner_gate` P0 RED verdicts), `reuse.rs` (Zero-Reuse Failed-Agent Ratchet across all 3 resume surfaces + 4-item allowlist), `relay.rs` (`NEEDS_SCOPE_EXPANSION` / `NEEDS_USER_DECISION` + active handoff brief injection), `recall_sync.rs` (presence-gated `mnema recall-sync`), `epistemic.rs` (R0/R1/R2 citation gate), `barrier.rs` (2-Phase Atomic `KEEP` Barrier `HEAD` + plugin SHA-256 parity), `portable_brief.rs` (`<800`-token `PostCompact` & `<1,000`-token `--markdown`), `gates.rs`, `measure/`, `activate.rs`, `praxis.rs`, `snapshot.rs`, `brief.rs`, `start.rs`, `memory.rs`, `handback.rs`, `background.rs`, `context.rs`, `drift.rs`, `first_edit.rs`, `hub.rs`, `quiet.rs`, `ready.rs`, `spend.rs`, `stores.rs`, `run.rs` |
| `crates/mh-proxy` | `server/` (lazy-spawn stdio MCP multiplexer, idle-reaper, non-error `indexing`), `schema_cache.rs` (`<5 ms` 0-spawn disk schema cache), `router.rs` (dynamic per-call `project_root`, operator-only `$HOME` override, multi-repo `DynamicPool`), `status.rs` (`<2 KB` compact default & verbose `harness_status` with honest 5-state `HealthState`), `brief_lint.rs` (anti-smuggling + H2 `#L<start>-L<end>` handoff verification), `facade/` (`harness_code_impact`, `harness_verify_diff`, `harness_remember`, `harness_recall`), `catalog.rs` (`HostProfile` allow-lists & AGY native-overlap suppression), `assist.rs`, `jobs.rs`, `seals.rs`, `text.rs` |
| `crates/mem-harness` | Binary CLI (`main.rs`), `gate_cmd.rs` (`gate status` & person-only `gate waive`), `measure_cmd.rs` (`measure` CLI & lead-only `harness_measure`), `agy_install.rs` (AGY plugin bundle generator), `doctor_checks.rs` (shadow-copy check, `PreToolUse` matcher check, 5-state `tool_ledger`), integration tests (`doc_parity.rs`, `hub_wiring.rs`, `install_paths.rs`, `protected_hooks.rs`, `zero_deps.rs`) |

---

## Hard Invariants

1. **Zero external crates (`crates/mem-harness/tests/zero_deps.rs`):**
   - Every workspace crate may ONLY depend on sibling workspace crates via `path = "../..."`.
   - `Cargo.lock` contains strictly **8 workspace packages** and **0 `source =`** external entries.
   - Every `[dependencies]` entry in each crate's `Cargo.toml` must actually be used in code.
2. **Rust-only shipping code:** Do not add runtime shell/Python/JS scripts outside the existing `npm/` platform launchers.
3. **Isolated `unsafe`:** All `unsafe` blocks and OS FFI calls MUST stay exclusively inside `crates/mh-sys/src/`.
4. **19 backends, 18 single-owner bindings, `0 ignored_disable`:**
   - `Config::builtin().backends.len() == 19` (14 core: `stele`, `wikifier`, `chisel`, `trammel`, `probatio`, `hub`, `relatum`, `libellus`, `adsertio`, `sigillum`, `vigil`, `mnema`, `atlas`, `praxis`; plus 5 optional Phase 5: `certum`, `limes`, `bilanx`, `fabrica`, `legatus`).
   - `Config::builtin().ownership.len() == 18`: includes `formal-verification` (`certum`), `tcb-axiom-ledger` (`limes`), `differential-fuzz-oracle` (`bilanx`), `toolchain-provisioning` (`fabrica`), and `cross-model-dispatch` (`legatus`, strictly lead-only).
   - Every backend's `*_DISABLE` env var is computed from `ownership` + `profile` + `backend.disable`; trimming an owner's `protect` tool or targeting a backend without `disable_env` is a hard config error.
   - At runtime, `mh-proxy/src/catalog.rs` checks whether any backend still offers a tool it was told to disable and surfaces any leak in `harness_status` under `ignored_disable` (**invariant: `ignored_disable` must be empty across all backends**).
5. **Project config security boundary:** `<project>/.mem-harness/harness.json` may ONLY set `PROJECT_KEYS` (`profile`, `brief`, `main_agent`, `listed_tools`). Unknown keys are hard errors at every layer; untrusted repos can never inject commands, routes, or prompt prose. `brief.praxis_mode` is strictly validated as `"off" | "shadow" | "canary" | "autonomous"` (default `"shadow"`).
6. **Windows NTFS path normalization & file identity (`mh-core::config`, `mh-core::project`, `mh-sys::file_id`, `mh-hooks::protect`):**
   - Path comparisons for `brief.protected` MUST normalize through `strip_windows_device_prefix` (`\\?\`, `\\.\`, `\\?\UNC\`), `normalize_ntfs_segment` (strip NTFS Alternate Data Streams `::$DATA`/`:ads` while preserving drive prefixes like `C:`, trim trailing `.` and ASCII spaces while preserving `.` and `..`), canonicalization (resolving Windows 8.3 short names and symlinks), OS file identity (`same_file` for hard links), and case-insensitive matching on Windows. Built-in guards also deny file-tool and shell writes under `<os-home>/.config/sigillum/` and `_harness/gate/`.
7. **Hook safety, budgets & hidden token policy:**
   - Start hooks (`SessionStart`, `SubagentStart`) strictly cap output at **9,500 chars** (under Claude Code's 10,000-char file-preview threshold). Lines are kept whole or cut at sentence boundaries; headings are never left orphaned at any budget.
   - **Never show `plan_tokens` or `handback_tokens` numbers to any agent.** Lines mentioning `{plan_tokens}` or `{handback_tokens}` are stripped automatically.
   - `harness_call` must NEVER appear in `allow_list` or `reviewer_allow_list` (it reaches write tools).
8. **Doc & manifest parity (`crates/mem-harness/tests/doc_parity.rs`):**
   - `Cargo.toml`, `server.json`, and all 6 `npm/mem-harness*/package.json` files must share the exact workspace version (`0.14.0`).
   - `README.md` MUST contain `"nineteen std-only"`, MUST NOT contain `"fourteen std-only"`, `"eleven std-only"`, or `"ten std-only"`, and MUST mention `Mnema`, `Atlas`, `Praxis`, `Velum`, `Certum`, `Limes`, `Bilanx`, `Fabrica`, `Legatus`, every Role Kernel, all 3 council templates (`verify_tracer`, `verify_breaker`, `verify_simplifier`), all 5 composite facades (`harness_code_impact`, `harness_verify_diff`, `harness_remember`, `harness_recall`, `harness_brief`), and every extra template.
   - `server.json` must describe nineteen tools and never `"fourteen"`, `"eleven"`, or `"ten std-only"`.

---

## Features & Schemas

- **8 Composable Role Kernels (`mh-core/default-harness.json`, `mh-proxy/src/assist.rs`):**
  - `ROLE_KERNELS`: `coordinator`, `scout`, `analyst`, `debugger`, `builder`, `runner`, `critic`, `steward` (+ `scout_brief` and templates `reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`).
  - `harness_template` composes `RoleKernel` + optional Relatum `domain_packs` (`<id>#<slug>`) + optional Chisel `verification_contract` (`R0`/`R1`/`R2`/`R3`, clamping unknown tiers upward to `R3`, `critic_blocking_scope`).
- **Curated short list (`CURATED_LISTED_TOOLS` and `curated_extras` in `mh-core/src/config/`):**
  - Enabled via `"listed_tools": "curated"`, `MEM_HARNESS_SHORTLIST=1`, or pasted from `mem-harness used-tools --curated`.
  - 18 fixed tools (hand-back tools included) plus up to 6 by the project's use and every tool a fix line names; only tools that are on are listed; `harness_call {tool, arguments}` reaches every unlisted enabled tool.
- **Praxis Lifecycle Hooks (`mh-hooks/src/praxis.rs`):**
  - Controlled via `brief.praxis_mode` (`"off" | "shadow" | "canary" | "autonomous"`, default `"shadow"`).
  - `SessionStart` / `SubagentStart` runs `praxis select` (strictly capped within `BRIEF_ROOM` = 9,500 chars; omits the Praxis brief block when empty) and persists `(episode_token, injected_lessons)` per `(session, agent_id)`.
  - `Stop` / `SubagentStop` runs `praxis ingest --from-siblings` (passing `TRAMMEL_DB_PATH`, or `--terminated-abnormally` on failure/timeout, with `--shadow` in shadow mode; skips empty turns and skips `distill`/`evaluate` when `kept: false`). Degrades silently if `praxis` is absent.
- **Hard Enforcement Gates (`mh-hooks/src/gates.rs`, `verdict/`, `protect/`, `snapshot.rs`):**
  - `PreToolUse` hard-denies edits matching `brief.protected` (resolving 8.3 short names, hard links, and repo-root `.mem-harness/harness.json` from parent folders), `.sigillum/spec-lock.manifest*` / `.sigillum/allowlist.json*` and locked ancestor directories, built-in writes under `<os-home>/.config/sigillum/` and `_harness/gate/`, shell invocations of human-only `mem-harness gate waive`, `sigillum spec-lock init|apply-unlock`, `adsertio defer`, `fabrica provision`, and subagent `legatus` CLI calls, direct writes when `brief.coordinator_non_ic: true`, CoordinationHub locked/superseded files (`coordinationhub gate`), and reviewer dispatch ONLY when the diff named in the reviewer's prompt has a standing red per-diff verdict in `<harness>/gate/`.
  - `SubagentStop` checks only the stopping sub-agent's own `PostToolUse` writes against its start baseline (never blocking without a baseline, releasing on `stop_hook_active: true`, and reporting other agents' protected-file edits to the lead).
- **5-State `tool_ledger` (`mh-core/src/contract.rs`, `doctor_checks.rs`, `mh-proxy/src/status.rs`):**
  - Exact uppercase statuses `PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN`, `tool <= 120` chars, single-line `evidence <= 300` chars. Emitted by `mem-harness doctor --json` and `harness_status`.
- **Doctor Shadow-Copy & Matcher Checks (`crates/mem-harness/src/doctor_checks.rs`):**
  - Scans `.claude/`, `.gemini/`, `.agent/`, `.agy/` inside the project for workspace-local hook configs, rule files, or hook scripts referencing `mem-harness` (ignoring allow-list-only `.claude/settings.local.json`), warns when `~/.claude/settings.json` or `~/.gemini/config/plugins/mem-harness/hooks.json` has a stale `PreToolUse` matcher, and warns when a user config shadows built-in backends.
- **Antigravity (AGY) Native Protocol (`crates/mh-hooks/src/agy.rs`, `crates/mem-harness/src/agy_install.rs`):**
  - `mem-harness install --host agy` generates a strict-validating plugin (`agy plugin validate --strict`, `0` warnings) wiring the 5 AGY-supported events (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`), while `mem-harness hook --host agy` also supports `subagent-start`, `subagent-stop`, `pre-compact`, and `post-compact` via CLI, forwards AGY lifecycle events to `vigil hook --host agy` and `run_command` post-tool events to `chisel capture --hook --host agy` when installed, and parses AGY JSONL transcripts.
- **Conditional Activation, `<stored-data>` Fencing & Sub-Agent Measurement:**
  - `brief.conditional_activation` (default `true`, `mh-hooks/src/activate.rs`) skips context injection on pure non-coding Q&A root prompts while always recording the turn baseline and delivering pending lead news.
  - Stored text in briefs is fenced via embedded Velum `crates/mh-core/src/velum/` (`fence_stored_data`).
  - `mem-harness measure` CLI and lead-only `harness_measure` MCP tool summarize `<harness>/runs.jsonl` (never shown to sub-agents).
  - `routes[].do_not_use_for` (`{pattern, route_to}`) demotes wrong tools and redirects in `harness_ask`.

---

## Build, Lint & Test Commands

```sh
cargo fmt --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

When running live integration tests against staged companion binaries (PowerShell 5.1):

```powershell
$env:PATH = "<path-to-staged-bins>;$env:PATH"
cargo test --workspace --locked
```

Key targeted suites:
- `cargo test --locked -p mem-harness --test doc_parity --test zero_deps --test protected_hooks --test install_paths`
- `cargo test --locked -p mh-hooks --test section2_gates --test host_envelopes`
- `cargo test --locked -p mh-proxy --test section2_proxy --test proxy`
- `cargo test --locked -p mh-backend --test groups --test stdio`

---

## Safety & Gotcha Notes

- **Windows PowerShell 5.1 encoding trap:** Never write `harness.json` via `>` (PowerShell 5.1 writes UTF-16, which Mem-Harness refuses). Use `Set-Content -Encoding utf8`.
- **Windows upgrade locking:** Close Claude Code / AGY before replacing a running `mem-harness.exe`.
- **No double MCP registration:** Never register individual backend MCP servers alongside `mem-harness` in Claude Code or AGY (tools appear twice). Under **Claude Code**, keep Vigil's hooks (`vigil hook <event>`) installed separately because Mem-Harness does not forward Claude Code hooks to Vigil; under **AGY**, Mem-Harness automatically forwards `session-start`, `stop`, `subagent-start`, and `subagent-stop` to `vigil hook --host agy <event>`.
- **No workspace shadow copies:** Keep AGY/Claude Code `mem-harness` hooks and rules strictly in the global install/plugin; workspace-local copies cause duplicate fires and are flagged by `mem-harness doctor`.
- **Environment propagation:** Every child backend server and CLI command launched by Mem-Harness receives `MEM_HARNESS=1`, `MEM_HARNESS_TOOL_PREFIX`, and every backend's external store env var (`STELE_CONTEXT_STORAGE_DIR`, `PROBATIO_CACHE_DIR`, `ATLAS_DIR`, `CERTUM_CACHE_DIR`, `LIMES_CACHE_DIR`, `CHISEL_STORAGE_DIR`, `TRAMMEL_DB_PATH`, `PRAXIS_DIR`, `BILANX_STORE_DIR`, `LEGATUS_DIR`, `LEGATUS_RUNS_FILE`, `VIGIL_GROUPS_FILE`) so Adsertio and Praxis resolve moved sibling stores automatically.
