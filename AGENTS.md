# Mem-Harness — Agent Contract (`AGENTS.md`)

Mem-Harness (`v0.13.0`) is the **orchestration proxy, lifecycle hook host, single-owner deduplicator, and hard enforcement gatekeeper** of the IronAdamant suite. It fronts all **fourteen std-only** Rust tools (`stele`, `wikifier`, `chisel`, `trammel`, `probatio`, `hub`, `relatum`, `libellus`, `adsertio`, `sigillum`, `vigil`, `mnema`, `atlas`, `praxis`, with `Velum` as the shared pure-`std` core) as one stdio MCP server (`mem-harness mcp`) and one set of native lifecycle hooks (`mem-harness hook [--host claude|agy] <event>`) for Claude Code and Antigravity (AGY).

Read [DESIGN.md](DESIGN.md) for historical design rationale and [README.md](README.md) for user setup and reference.

---

## Workspace Architecture Map (8 Internal Crates)

| Crate | Responsibility & Key Modules |
| --- | --- |
| `crates/mh-json` | Strict, zero-dep JSON `Value`, parser, and serializer preserving raw number text for exact JSON-RPC ID and argument passthrough |
| `crates/mh-sys` | **Sole `unsafe` crate**: OS process groups (`signal_group`, `signal`), Linux `PR_SET_PDEATHSIG`/subreaper, descendant enumeration, Windows kill-on-close Job Objects and non-inherited stdio handles, `file_id.rs` (OS file identity for hard links + `os_home_dir` from OS user profile) |
| `crates/mh-core` | `default-harness.json` (embedded), `config.rs` (3-layer config, 13 ownership bindings, `ROLE_KERNELS`, 18-tool `CURATED_LISTED_TOOLS` plus `curated_extras` (use, fix lines), `brief.praxis_mode`, `normalize_ntfs_segment` & `strip_windows_device_prefix`), `velum/` (embedded Velum `fence` subset for `<stored-data>` fencing, verified by `velum embed-check`), `contract.rs` (5-state `tool_ledger`, `VerificationContract`), `identity.rs`, `project.rs` (canonicalizing 8.3 short names & symlinks), `storage.rs`, `inbox.rs`, `usage.rs`, `offered.rs`, `text.rs` |
| `crates/mh-backend` | `Backend` trait, `stdio.rs` (`StdioBackend` spawning/supervising child MCP servers with computed `*_DISABLE` and store envs), `bin/mh-fake-mcp.rs` test double |
| `crates/mh-adapters` | Direct read-only native readers (`relatum.rs` for `.swarmnotes/` rules and seal-open verification) |
| `crates/mh-hooks` | `hook.rs` (Claude Code & AGY dispatcher), `agy.rs` (AGY protojson protocol & JSONL transcript parser), `activate.rs` (conditional root activation preserving turn baseline & lead news), `praxis.rs` (Praxis Start/Stop episode binding, `TRAMMEL_DB_PATH` forwarding, empty-turn skip in `shadow` mode), `gates.rs` + `verdict/` (per-diff reviewer gate keyed by `worktree`/`base`/`head`, Chisel 0.29/0.28 compat, person-only waivers, `VerificationContract` persistence), `protect.rs` (`brief.protected` with 8.3/hard-link/parent-folder checks + built-in `~/.config/sigillum/` & shell write guards), `measure/` (`runs.jsonl` per-subagent measurement & median report), `snapshot.rs`, `brief.rs` (`<stored-data>` fencing), `start.rs`, `memory.rs`, `handback.rs`, `background.rs`, `context.rs`, `drift.rs`, `first_edit.rs`, `hub.rs`, `quiet.rs`, `ready.rs`, `spend.rs`, `stores.rs`, `run.rs` |
| `crates/mh-proxy` | `server.rs` (stdio MCP multiplexer, `listed_tools` shortlist, `harness_call`, JSON-array string coercion, failure ring, `gate` status), `catalog.rs` (tool routing, `hide_tools`/`only_tools`, `ignored_disable` audit, live `probatio` `reviewer_tools`), `assist.rs` (`harness_ask` with `do_not_use_for` negative triggers, `harness_template`, `harness_lint_brief`), `jobs.rs` (async job watcher -> inbox), `seals.rs` (ordered Libellus/Relatum seal feed to CoordinationHub), `text.rs` |
| `crates/mem-harness` | Binary CLI (`main.rs`), `gate_cmd.rs` (`gate status` & person-only `gate waive`), `measure_cmd.rs` (`measure` CLI & lead-only `harness_measure`), `agy_install.rs` (AGY plugin bundle generator), `doctor_checks.rs` (shadow-copy check, `PreToolUse` matcher check, 5-state `tool_ledger`), integration tests (`doc_parity.rs`, `hub_wiring.rs`, `install_paths.rs`, `protected_hooks.rs`, `zero_deps.rs`) |

---

## Hard Invariants

1. **Zero external crates (`crates/mem-harness/tests/zero_deps.rs`):**
   - Every workspace crate may ONLY depend on sibling workspace crates via `path = "../..."`.
   - `Cargo.lock` contains strictly **8 workspace packages** and **0 `source =`** external entries.
   - Every `[dependencies]` entry in each crate's `Cargo.toml` must actually be used in code.
2. **Rust-only shipping code:** Do not add runtime shell/Python/JS scripts outside the existing `npm/` platform launchers.
3. **Isolated `unsafe`:** All `unsafe` blocks and OS FFI calls MUST stay exclusively inside `crates/mh-sys/src/`.
4. **14 backends, 13 single-owner bindings, `0 ignored_disable`:**
   - `Config::builtin().backends.len() == 14` (`stele`, `wikifier`, `chisel`, `trammel`, `probatio`, `hub`, `relatum`, `libellus`, `adsertio`, `sigillum`, `vigil`, `mnema`, `atlas`, `praxis`).
   - `Config::builtin().ownership.len() == 13`: `locks` (`hub`), `messages` (`hub`), `task-board` (`libellus`), `sub-agent-registry` (`host`), `rules` (`relatum`), `private-notes` (`libellus`), `shared-notes` (`relatum`), `file-change-journal` (`wikifier`), `plan-handoff-notes` (`trammel`), `claims` (`adsertio`), `cross-project-semantic-memory` (`mnema`), `macro-architecture-graph` (`atlas`), `rsi-lesson-lifecycle` (`praxis`).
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
   - `Cargo.toml`, `server.json`, and all 6 `npm/mem-harness*/package.json` files must share the exact workspace version (`0.13.0`).
   - `README.md` MUST contain `"fourteen std-only"`, MUST NOT contain `"eleven std-only"` or `"ten std-only"`, and MUST mention `Mnema`, `Atlas`, `Praxis`, `Velum`, every Role Kernel (`` `coordinator` ``, `` `scout` ``, `` `analyst` ``, `` `debugger` ``, `` `builder` ``, `` `runner` ``, `` `critic` ``, `` `steward` ``), and every extra template (`` `scout_brief` ``, `` `reviewer` ``, `` `finisher` ``, `` `checker` ``, `` `handback` ``, `` `review` ``, `` `lead` ``).
   - `server.json` must describe fourteen tools and never `"eleven"` or `"ten std-only"`.

---

## Features & Schemas

- **8 Composable Role Kernels (`mh-core/default-harness.json`, `mh-proxy/src/assist.rs`):**
  - `ROLE_KERNELS`: `coordinator`, `scout`, `analyst`, `debugger`, `builder`, `runner`, `critic`, `steward` (+ `scout_brief` and templates `reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`).
  - `harness_template` composes `RoleKernel` + optional Relatum `domain_packs` (`<id>#<slug>`) + optional Chisel `verification_contract` (`R0`/`R1`/`R2`, `critic_blocking_scope`).
- **Curated short list (`CURATED_LISTED_TOOLS` and `curated_extras` in `mh-core/src/config.rs`):**
  - Enabled via `"listed_tools": "curated"`, `MEM_HARNESS_SHORTLIST=1`, or pasted from `mem-harness used-tools --curated`.
  - 18 fixed tools (hand-back tools included) plus up to 6 by the project's use and every tool a fix line names; only tools that are on are listed; `harness_call {tool, arguments}` reaches every unlisted enabled tool.
- **Praxis Lifecycle Hooks (`mh-hooks/src/praxis.rs`):**
  - Controlled via `brief.praxis_mode` (`"off" | "shadow" | "canary" | "autonomous"`, default `"shadow"`).
  - `SessionStart` / `SubagentStart` runs `praxis select` (strictly capped within `BRIEF_ROOM` = 9,500 chars; omits the Praxis brief block when empty) and persists `(episode_token, injected_lessons)` per `(session, agent_id)`.
  - `Stop` / `SubagentStop` runs `praxis ingest --from-siblings` (passing `TRAMMEL_DB_PATH`, or `--terminated-abnormally` on failure/timeout, with `--shadow` in shadow mode; skips empty turns and skips `distill`/`evaluate` when `kept: false`). Degrades silently if `praxis` is absent.
- **Hard Enforcement Gates (`mh-hooks/src/gates.rs`, `verdict/`, `protect.rs`, `snapshot.rs`):**
  - `PreToolUse` hard-denies edits matching `brief.protected` (resolving 8.3 short names, hard links, and repo-root `.mem-harness/harness.json` from parent folders), built-in writes under `<os-home>/.config/sigillum/` and `_harness/gate/`, shell `mem-harness gate waive`, direct writes when `brief.coordinator_non_ic: true`, CoordinationHub locked/superseded files (`coordinationhub gate`), and reviewer dispatch ONLY when the diff named in the reviewer's prompt has a standing red per-diff verdict in `<harness>/gate/`.
  - `SubagentStop` checks only the stopping sub-agent's own `PostToolUse` writes against its start baseline (never blocking without a baseline, releasing on `stop_hook_active: true`, and reporting other agents' protected-file edits to the lead).
- **5-State `tool_ledger` (`mh-core/src/contract.rs`, `doctor_checks.rs`, `mh-proxy/src/server.rs`):**
  - Exact uppercase statuses `PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN`, `tool <= 120` chars, single-line `evidence <= 300` chars. Emitted by `mem-harness doctor --json` and `harness_status`.
- **Doctor Shadow-Copy & Matcher Checks (`crates/mem-harness/src/doctor_checks.rs`):**
  - Scans `.claude/`, `.gemini/`, `.agent/`, `.agy/` inside the project for workspace-local hook configs, rule files, or hook scripts referencing `mem-harness` (ignoring allow-list-only `.claude/settings.local.json`), and warns when `~/.claude/settings.json`'s `PreToolUse` matcher lacks `Agent|Task|SendMessage`.
- **Antigravity (AGY) Native Protocol (`crates/mh-hooks/src/agy.rs`, `crates/mem-harness/src/agy_install.rs`):**
  - Handles all 9 AGY lifecycle events (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `Stop`), parses AGY JSONL transcripts, and generates a complete installable plugin bundle via `mem-harness install --host agy`.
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
- **No double MCP registration:** Never register individual backend MCP servers alongside `mem-harness` in Claude Code or AGY (tools appear twice). Exception: keep Vigil's hooks (`vigil hook <event>`) installed separately because Mem-Harness does not run Vigil's hooks.
- **No workspace shadow copies:** Keep AGY/Claude Code `mem-harness` hooks and rules strictly in the global install/plugin; workspace-local copies cause duplicate fires and are flagged by `mem-harness doctor`.
- **Environment propagation:** Every child backend server and CLI command launched by Mem-Harness receives `MEM_HARNESS=1`, `MEM_HARNESS_TOOL_PREFIX`, and every backend's external store env var (`STELE_CONTEXT_STORAGE_DIR`, `ATLAS_DIR`, `CHISEL_STORAGE_DIR`, `TRAMMEL_DB_PATH`, `PRAXIS_DIR`, etc.) so Adsertio and Praxis resolve moved sibling stores automatically.
