# Mem-Harness

[![CI](https://github.com/IronAdamant/Mem-Harness/actions/workflows/ci.yml/badge.svg)](https://github.com/IronAdamant/Mem-Harness/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

**One unified front door for AI coding assistants: nineteen specialized engineering tools (14 core + 5 optional Phase 5), zero duplicate clutter, lazy-spawn speed, memory that survives long sessions, and real guardrails against drift.**

## Why this matters (in plain English)

Giving an AI coding assistant specialized tools — code search, test-impact analysis, mutation testing, change plans, project rules, shared notes, file locks, claim verification, stuck-process monitoring, cross-project semantic memory, macro architecture graphs, autonomous lesson-lifecycle routing, and optional formal verification, trust-boundary TCB auditing, differential equivalence & fuzz testing, offline toolchain & SecOps auditing, and lead-only cross-model delegation — makes it far more reliable. Wiring up nineteen separate tools by hand, however, causes immediate headaches:

- **Context bloat & duplicate tools:** Listing 150+ tools on every turn eats context budget and confuses the model when four different tools offer file locking or three offer note-taking.
- **Amnesia after compaction or sub-agent handoffs:** When a long chat compacts or spawns a worker sub-agent, project rules, open issues, and active plans vanish unless reloaded automatically.
- **Silent drift and broken guardrails:** A sub-agent edits a protected policy file, touches files outside its assigned scope through a shell command, works inside a paused area, or hands back guesses instead of verified claims.
- **Polluted repositories:** Indexes and local databases pile up inside your project directory and risk being committed by accident.

Mem-Harness sits cleanly in front of all nineteen tools as **one MCP server and one set of lifecycle hooks** for both **Claude Code** and **Antigravity (AGY)**:

- **One owner per capability:** Overlapping features are automatically assigned to a single authoritative tool — no split lock tables, no duplicate note stores.
- **~85% smaller tool menu:** A curated short list (18 fixed tools, plus the ones the project uses most and the ones a fix line names) shrinks the per-turn tool list to a small part of the whole while keeping every other enabled tool one call away.
- **Memory that survives compaction:** Project rules, active plans, unverified claims, open work, and recent decisions return automatically in one concise brief at session start, after compaction, and for every sub-agent.
- **Real enforcement, not just polite reminders:** Protected files (including Windows 8.3 short names, hard links, and sessions opened from a parent folder), Sigillum's signing config under `~/.config/sigillum/`, non-IC coordinator boundaries, paused plan areas, and per-diff reviewer suppression gates are actively enforced.
- **Clean repositories:** All search indexes, test databases, and coordination stores live outside your git checkout, with automatic `.git/info/exclude` protection.

### Everyday examples

- **Resuming after a long session compacts:** Instead of re-explaining your rules, architecture, and failing checks, the assistant immediately receives a tight, structured brief of active rules, unverified claims, open tasks, and current plan state.
- **Running multi-agent build and review lanes:** Each sub-agent automatically gets the right composable role playbook (`scout`, `builder`, `runner`, `critic`, `debugger`, etc.), cannot write outside its declared scope or touch protected files, and has its final hand-back report saved neatly to `.swarmwork/handbacks/` for the lead.
- **Switching between Claude Code and Antigravity (AGY):** Both assistants share the exact same project stores, rules, claims, and lifecycle guardrails with zero duplicate workspace configs.

### Key benefits — and boundaries

- **Claude Code and AGY still run the show:** The host still runs the reasoning loop, file editors, and compaction; Mem-Harness stays out of the way on non-coding Q&A prompts (0-token conditional activation).
- **Zero dependencies:** Pure std-only Rust workspace with zero third-party crates. MIT licensed.

> Everything below this line is the **Technical Reference** for engineers. If you are an AI coding agent working in or with this repository, read [AGENTS.md](AGENTS.md) and [DESIGN.md](DESIGN.md) first.

---

## Technical Reference

### Architecture & Zero-Dependency Guarantee

Mem-Harness (`v0.14.0`) is one MCP server and one set of Claude Code and Antigravity (AGY) hooks in front of **nineteen std-only** Rust tools — **14 core**: **Probatio**, **CoordinationHub**, **Wikifier**, **Stele-context**, **Adsertio**, **Libellus**, **Chisel**, **Trammel**, **Relatum**, **Sigillum**, **Vigil**, **Mnema**, **Atlas**, and **Praxis**, plus **5 optional Phase 5**: **Certum**, **Limes**, **Bilanx**, **Fabrica**, and **Legatus** (strictly lead-only) — sharing the embedded pure-`std` **Velum v0.3.6** core (`crates/mh-core/src/velum/`, verified via `velum embed-check`).

- **Zero external crates:** 8 internal workspace crates (`mh-json`, `mh-core`, `mh-backend`, `mh-adapters`, `mh-hooks`, `mh-proxy`, `mh-sys`, `mem-harness`); `Cargo.lock` contains strictly 8 workspace packages and 0 external dependencies (enforced by `crates/mem-harness/tests/zero_deps.rs`). All `unsafe` OS FFI lives solely in `mh-sys`.
- **Single-owner deduplication (18 bindings, `0 ignored_disable`):** `crates/mh-core/default-harness.json` defines 18 single-owner feature bindings; each backend's `*_DISABLE` environment variable is computed automatically and verified at runtime (`harness_status` flags any leaked tool under `ignored_disable`):

| Feature | Single Owner | Disabled Elsewhere |
| --- | --- | --- |
| `locks` | `hub` | `chisel/locks`, `stele/locks`, `trammel/locks` |
| `messages` | `hub` | `stele/messages` |
| `task-board` | `libellus` | `hub/tasks` |
| `sub-agent-registry` | `host` | `hub/spawn` |
| `rules` | `relatum` | `trammel/add_constraint, get_constraints, deactivate_constraint` |
| `private-notes` | `libellus` | `stele/notes, kv` |
| `shared-notes` | `relatum` | — |
| `file-change-journal` | `wikifier` | — |
| `plan-handoff-notes` | `trammel` | — |
| `claims` | `adsertio` | — |
| `cross-project-semantic-memory` | `mnema` | — |
| `macro-architecture-graph` | `atlas` | — |
| `rsi-lesson-lifecycle` | `praxis` | — |
| `formal-verification` | `certum` | — |
| `tcb-axiom-ledger` | `limes` | — |
| `differential-fuzz-oracle` | `bilanx` | — |
| `toolchain-provisioning` | `fabrica` | — |
| `cross-model-dispatch` | `legatus` | — (strictly lead-only; blocked for sub-agents) |

Design & contracts: [DESIGN.md](DESIGN.md). AI agent contract: [AGENTS.md](AGENTS.md). Benchmarks (measured against standalone tool wiring): [bench/](bench/).

### Key Capabilities

1. **8 Composable Role Kernels (`RoleKernel x DomainPack`) + 3-Lens Verification Council:** `coordinator`, `scout` (+ `scout_brief` requiring `verified_absences` probe proof and `git log -S` / `git blame` fallback), `analyst`, `debugger` (5-part `S <- T <- P <- I <- D` root-cause dossier), `builder` (Rattle anti-gaming & Zero-Trust Prompt clauses), `runner` (Rattle anti-gaming), `critic` (dual-input `UNTRUSTED INPUT` Joint Prompt + Diff Audit, Four-Lens Anti-Sycophancy Adjudication with Degree-2 cap, Writer Pushback Duty, Deterministic Disproof Filters `CONFIRMED` / `NEEDS_PROOF` / `HARDENING` capped at `P2`, Round-2 `RESOLVED | PARTIAL | REGRESSED | OPEN` delta scorecard, `PASS`-on-clean, tri-state `simplicity` verdict), and `steward` (2-Phase Atomic Stage 4 `KEEP` Curation Barrier with `HEAD` match check and plugin SHA-256 parity), plus the 3-Lens Verification Council templates (`verify_tracer`, `verify_breaker`, `verify_simplifier` with fail-closed `council_rollup`), composable with Relatum `<id>#<slug>` `domain_packs` and Chisel's `verification_contract` (`R0`/`R1`/`R2`/`R3`, clamping unknown tiers upward to `R3`), alongside the built-in templates (`reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`).
2. **Lazy-Spawn Proxy, Disk Schema Cache & 5 Composite Facade Tools:**
   - **Zero-spawn startup (`<5 ms` `tools/list`):** Tool schemas are cached on disk under `~/.mem-harness/schema-cache/` keyed by `(binary_path, mtime, size, version, disable_env_hash)`. Installed backends lazy-spawn on first call and idle-reap after `idle_reap_s` (default `600s`); uninstalled optional backends skip gracefully.
   - **Dynamic per-call `project_root` & `$HOME` hard refusal:** Every tool call accepts `project_root` (routing dynamically across multiple git repos/worktrees) and hard-refuses `$HOME`, OS system directories, filesystem roots, and external non-git directories (`allow_home_root` is strictly operator-controlled via `MEM_HARNESS_ALLOW_HOME_ROOT=1` or CLI `--allow-home-root`, never overridable via MCP tool arguments). `SessionStart` fires non-blocking background `--warm` for installed indexers scoped strictly to single git repositories (never `$HOME` or multi-project container folders; disable with `MEM_HARNESS_NO_WARM=1`), and structured `status: "indexing"` replies are never logged into `failures.by_backend`.
   - **5 Promoted Composite Facades (`<2 KB` compact default):** `harness_code_impact` (`stele` + `wikifier` + `atlas` + `limes`), `harness_verify_diff` (`chisel` + `probatio` + `adsertio` + `certum` + `bilanx`, chaining chisel-impacted tests into `probatio_mutate_diff`), `harness_remember` (`relatum` + `libellus` + `mnema` + `praxis` routed by `(scope, kind)`), `harness_recall` (`relatum` + `libellus` + `mnema` + `praxis` + `adsertio` hybrid deduplicated), and `harness_brief` (`<800`-token compact brief or `markdown: true` `<1,000`-token portable export).
   - **First-class `HostProfile` (`--host agy | claude | generic`):** Emits host-aware `allow_list`/`reviewer_allow_list` (`read_file, run_command, call_mcp_tool` under AGY vs `Read, Glob, Grep` under Claude), mutes overlapping `hub`/`vigil`/`libellus` tools from AGY's default listed menu unless `shared_worktree_locks: true`, and keeps `legatus_*` strictly lead-only alongside `harness_measure`.
   - **Curated short list (`listed_tools: "curated"` / `MEM_HARNESS_SHORTLIST=1`):** lists only tools that are on, plus the `harness_*` tools; every other enabled backend tool stays reachable via `harness_call {tool, arguments}` and discoverable via `harness_ask`.
   - Fixed part (`CURATED_LISTED_TOOLS`, 18): `stele_find_references`, `stele_find_definition`, `stele_impact_radius`, `wikifier_get_dependents`, `chisel_diff_impact`, `adsertio_view`, `adsertio_claim`, `libellus_note`, `libellus_board`, `relatum_get`, `relatum_new`, `hub_hand_back`, `sigillum_verify`, `vigil_stale`, `probatio_seed_faults`, `probatio_mutate_diff`, `probatio_mutate_patch`, `trammel_verify_step`. A fixed entry whose tool is off (an older Probatio, a hub group switched off) is left out without a warning.
   - Added per project: up to 6 backend tools the project called at least twice in its last 10 sessions (as `mem-harness used-tools` counts them), and every `<backend>_<tool>` name in the last readiness check's fix lines (so `atlas_build`, `wikifier_update_maps` are listed when the brief tells an agent to call them). Mnema, Atlas and Praxis come in this way, not by default.
3. **Hard Enforcement Gates (`mh-hooks/src/gates.rs`, `verdict/`, `protect/`, `reuse.rs`, `relay.rs`, `epistemic.rs`, `snapshot.rs`):**
   - **Per-diff reviewer gate:** Verdicts belong to one committed diff (`worktree`, `base`, `head`) in `<harness>/gate/`. Added suppressions reported by `chisel_diff_impact` OR `P0` violations from `chisel_runner_gate` turn that diff red — never `allows_with_reason`, never iterator `.skip(...)`, and never an answer from a map behind `HEAD`. A red verdict stops only a reviewer started on that same diff, names full evidence (tool, worktree, `base..head`, time, `file:line` and line text), and appears in `harness_status`, the lead's brief, and `mem-harness gate status [--json]`. It clears when a new commit replaces `HEAD` or when a person waives that exact diff from an interactive terminal (`mem-harness gate waive --worktree ... --base ... --head ... --reason ...`).
   - **Spec-Lock & Allowlist Protection (`protect/spec_lock.rs`):** Auto-ingests locked paths from `.sigillum/spec-lock.manifest` plus `.sigillum/spec-lock.manifest*` and `.sigillum/allowlist.json*` into `PreToolUse`, blocking file writes/edits, shell writes, Windows 8.3/NTFS ADS/hardlink aliases, **ancestor-directory renames/deletes**, and shell invocations of human-only `sigillum spec-lock init|apply-unlock`, `adsertio defer`, or `fabrica provision` (plus subagent `legatus` CLI calls).
   - **Zero-Reuse Failed-Agent Ratchet (`reuse.rs`):** Stamps `resumable: false`, `wave_id`, `generation`, and `surgical_round` in `runs.jsonl`; blocks resuming failed sessions across all 3 resume surfaces (`SendMessage`/`send_message`, `Agent`/`Task`/`invoke_subagent`, shell `agy -r`/`claude --resume`) with the 4-item Succeeded-Only Allowlist and hard caps on `Gen >= 3` / `surgical_round > 2`.
   - **Clean Escalation Relays, Presence-Gated `mnema recall-sync`, & Coupling-Zone Epistemic Gate:** `SubagentStart` injects active handoff brief paths for `critic`/`reviewer`/council roles and runs presence-gated `mnema recall-sync` (zero DB auto-create on read, `>= 2` distinct non-ID term floor, inactive filtering); `SubagentStop` cleanly relays `NEEDS_SCOPE_EXPANSION` and `NEEDS_USER_DECISION` blocks without marking agents failed and verifies `#L<start>-L<end>` / `#<section>` leaf citations on `R1`/`R2` zones (`R0` Green skips with 0 token tax).
   - **What a person-only waiver stops (and cannot stop):** `mem-harness gate waive` requires a real terminal (`stdin` and `stdout` both TTYs) and refuses agent session environment variables (`CLAUDECODE`, `CLAUDE_CODE_*`, `ANTIGRAVITY_*`, `MEM_HARNESS=1`, etc.); `PreToolUse` also denies shell `gate waive` commands and edits to `_harness/gate/`. Like any local OS-user safeguard, it prevents accidental or automated agent self-waivers inside the host session, but cannot stop a host process that already runs outside the harness's hooks with direct filesystem access.
   - **Protected paths & built-in Sigillum guard:** `PreToolUse` hard-denies writes matching `brief.protected` (resolving Windows 8.3 short names, NTFS case/ADS/trailing-dot/verbatim prefixes, hard links by OS file identity, and repo-root `.mem-harness/harness.json` even when the session started in a parent folder), optional `brief.coordinator_non_ic` direct writes, and — unconditionally, with no config needed — file-tool or shell writes under `<os-home>/.config/sigillum/` (looked up from the OS user profile, ignoring spoofed `HOME`/`USERPROFILE`).
   - **Own-writes `SubagentStop` scope check:** Tracks each sub-agent's own `PostToolUse` writes against its start baseline (never blocking when no baseline exists, always releasing on `stop_hook_active: true`, and reporting other agents' protected-file edits to the lead without blaming the stopping sub-agent).
   - Chisel's `verification_contract` is injected identically into `builder`, `runner`, and `critic`/`reviewer` cards.
4. **Native Antigravity (AGY) Lifecycle Integration (`mem-harness install --host agy`):** Generates `plugin.json`, `hooks.json` wiring the 5 AGY-supported lifecycle events (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`) directly to native `mem-harness hook --host agy <event>` so `agy plugin validate --strict` passes with `0` warnings (while `pre-compact`, `post-compact` — persisting `from-compact` notes and injecting a `<800`-token repo-scoped brief via `injectSteps` — `subagent-start`, and `subagent-stop` remain supported via CLI for compatibility), forwards AGY `session-start`/`stop`/`subagent-start`/`subagent-stop` to `vigil hook --host agy <event>` and `run_command` post-tool events to `chisel capture --hook --host agy` when installed, and parses AGY JSONL transcripts (`mh-hooks/src/agy.rs`).
5. **`mem-harness doctor` Shadow-Copy Check, Matcher Check & 5-State `tool_ledger`:** Flags workspace-local hook/rule/plugin shadow copies under `.claude/`, `.gemini/`, `.agent/`, `.agy/` (without false-alarming on `.claude/settings.local.json` that only allow-lists `mcp__mem-harness__*` permissions), warns when `~/.claude/settings.json`'s `PreToolUse` matcher is missing `Agent|Task|SendMessage`, and emits a uniform 5-state `tool_ledger` (`PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN`) in both `doctor --json` and `harness_status`.
6. **Negative-Trigger Routing, Conditional Activation & `<stored-data>` Fencing:**
   - `routes[].do_not_use_for` -> `route_to` demotes mismatched tools and redirects cleanly in `harness_ask`.
   - `brief.conditional_activation` (default `true`) skips context injection on pure non-coding Q&A prompts while always recording the turn baseline and delivering pending lead news.
   - Stored text in briefs (Libellus notes, Relatum rules, Adsertio claims, CoordinationHub plan and open work) is wrapped in `<stored-data>` fences using the embedded Velum `fence` subset (`crates/mh-core/src/velum/`), escaping any embedded closing tags.
7. **Sub-Agent Measurement (`mem-harness measure` & `harness_measure`):**
   - Records every sub-agent run locally in `<harness>/runs.jsonl` (nothing leaves the machine): lane, agent type, end state (`running`, `paused`, `handed back`, `stopped`), turns, total tokens (from transcripts), wall time, and per-backend tool calls.
   - Summarizes by agent kind with a median comparison table (runs with backend X vs without backend X), filterable by `--since`, `--lane`, and `--agent-type` (text table or `--json`).
   - **What it measures, and what it cannot tell you:** It measures observational turn counts, token totals, wall time, and tool usage across completed runs. It is **not** a controlled experiment — runs differ in task size, codebase familiarity, and prompt complexity — so always check the sample counts (`with_count` / `without_count`) before drawing conclusions. `harness_measure` is omitted from sub-agent allow-lists, blocked by `PreToolUse` hooks for sub-agents (direct, via `harness_call`, or via shell `mem-harness measure`), and refused when sub-agent environment variables are set (on a shared MCP server without `PreToolUse` hooks, an unrestricted sub-agent could still reach the tool).

### Install

Ensure the core suite binaries are on `PATH`, in `~/.mem-harness/bin`, or in `~/.cargo/bin` (uninstalled optional Phase 5 backends skip gracefully and show as `NOT_INSTALLED` while the rest operate normally).

**From npm** (Linux x64/arm64, macOS x64/arm64, Windows x64; Node 18+ runs only the launcher while hooks invoke the native binary directly):

```sh
npm install -g @iron_adamant/mem-harness
mem-harness doctor
```

Use `npm install -g` rather than `npx` when wiring hooks: `mem-harness install` prints the versionless native binary path inside the global platform package so `npm install -g @iron_adamant/mem-harness@latest` upgrades in place (on Windows, close Claude Code / AGY before upgrading a running `.exe`).

**From source** (Rust 1.83+, zero external crates):

```sh
git clone https://github.com/IronAdamant/Mem-Harness && cd Mem-Harness
cargo install --path crates/mem-harness --locked   # -> ~/.cargo/bin/mem-harness
mem-harness doctor
```

Prebuilt release archives with `SHA256SUMS` are published on [GitHub Releases](https://github.com/IronAdamant/Mem-Harness/releases). MCP Registry name: `io.github.IronAdamant/mem-harness`.

### Wire into Claude Code (once, globally)

```sh
mem-harness install
```

Prints backup commands (`*.bak-mem-harness-<date>`), `claude mcp add --scope user mem-harness -- <path> mcp`, commands to remove replaced per-tool servers, and the `hooks` block for `~/.claude/settings.json` (`SessionStart`, `UserPromptSubmit`, `PreToolUse` on `Write|Edit|MultiEdit|NotebookEdit|Bash|Agent|Task|SendMessage|mcp__mem-harness__harness_measure|mcp__mem-harness__harness_call|mcp__mem-harness__legatus_.*|mcp__mem-harness__bilanx_run|mcp__mem-harness__bilanx_replay|mcp__mem-harness__praxis_oracle|delete_file|remove_file|move_file|rename_file|copy_file|apply_patch`, `PostToolUse`, `SubagentStart`, `PreCompact`, `PostCompact`, `Stop`, `SubagentStop`). Restart Claude Code and confirm `/mcp` shows `mem-harness`.

### Wire into Antigravity (AGY)

```sh
mem-harness install --host agy
```

Writes a ready-to-install AGY plugin (`plugin.json`, `hooks.json` wiring the 5 AGY-supported lifecycle events to native `mem-harness hook --host agy <event>` for strict `agy plugin validate --strict` compliance, and `rules/AGENTS.md`) and prints the `agy mcp add`, `agy plugin validate --strict`, and `agy plugin install` commands (the MCP server is registered globally via `agy mcp add` so AGY launches it in the active workspace rather than the plugin directory). AGY and Claude Code share the same project stores and memory files. Keep hook/rule definitions in the installed global plugin — never workspace-local shadow copies (`mem-harness doctor` flags shadow copies).

### Manual MCP Entry (Other Hosts)

```json
{ "mcpServers": { "mem-harness": { "command": "mem-harness", "args": ["mcp"] } } }
```

Note: Under **Claude Code**, install Vigil's hooks (`vigil hook <event>`) separately beside Mem-Harness's hooks (Mem-Harness fronts `vigil-mcp` tools without running Claude Code Vigil hooks). Under **AGY**, Mem-Harness automatically forwards `session-start`, `stop`, `subagent-start`, and `subagent-stop` to `vigil hook --host agy <event>` when `vigil` is installed.

### Everyday CLI & MCP Quickstart

| CLI Command | Does |
| --- | --- |
| `mem-harness mcp [--host agy\|claude\|generic]` | Serve MCP on stdio with lazy-spawn, disk schema cache, and host profile |
| `mem-harness hook [--host auto\|claude\|agy] <event>` | Run a host lifecycle hook (`session-start`, `prompt-submit`, `pre-invocation`, `pre-tool`, `post-tool`, `subagent-start`, `pre-compact`, `post-compact`, `stop`, `subagent-stop`) |
| `mem-harness init` | Initialize `.swarmnotes`, `.libellus`, `.adsertio` if missing (modern tools also self-init on first write) |
| `mem-harness brief [--repo PATH] [--markdown] [--allow-home-root] [--agent NAME]` | Print the merged session/compaction brief (or `<1,000`-token portable Markdown export) |
| `mem-harness ownership` | Print the 18 single-owner feature bindings and disabled duplicates |
| `mem-harness doctor [--host agy\|claude\|generic] [--json]` | Check config, project, all 19 backend binaries & 5-state health/readiness, annotations, shadow-copy check, PreToolUse matcher, and 5-state `tool_ledger` |
| `mem-harness gate status [--json]` | Show standing per-diff reviewer gate verdicts, full evidence, and active/past waivers |
| `mem-harness gate waive --worktree PATH --base REV --head REV --reason TEXT` | Person-only terminal command to waive one red diff so a reviewer can start on it |
| `mem-harness measure [--since SPEC] [--lane NAME] [--agent-type KIND] [--json]` | Summarize recorded sub-agent runs (tokens, turns, wall time, end states, with/without backend medians) |
| `mem-harness read-only-tools [--host agy\|claude\|generic] [--json]` | Print host-aware read-only allow-list and reviewer allow-list (+ Probatio seeded-fault tools) |
| `mem-harness used-tools [--sessions N] [--top N] [--curated] [--json]` | Show top used tools, or print this project's curated short list (`--curated`: the fixed part plus its use and fix lines) |
| `mem-harness env [--powershell]` | Export external store env vars for direct CLI runs |
| `mem-harness projects [move\|forget]` | List, move, or prune per-project external store directories |
| `mem-harness install [--host claude\|agy] [--out DIR]` | Emit Claude Code settings or build AGY plugin bundle |
| `mem-harness print-config` | Print built-in `default-harness.json` |

| Native MCP Tool | Answers |
| --- | --- |
| `harness_status` | Default (`verbose: false`): `<2 KB` compact 5-state health summary (`UNINDEXED \| INDEXING \| READY_EMPTY \| READY \| ERROR` + `NOT_INSTALLED`), non-ready 1-line fixes, gate counts, active jobs, spec-lock summary, failure count. `verbose: true`: full per-backend diagnostics, host-aware `allow_list`/`reviewer_allow_list`, `ownership`, `failures`, `seal_feed`, and honest 5-state `tool_ledger` (never false-green `PASS` on 0-call/uninitialized stores) |
| `harness_code_impact` | Composite facade (`stele` + `wikifier` + `atlas` + `limes`), `<2 KB` compact default, gracefully skipping uninstalled backends |
| `harness_verify_diff` | Composite facade (`chisel` + `probatio` + `adsertio` + `certum` + `bilanx`), chaining chisel-impacted test targets directly into `probatio_mutate_diff` |
| `harness_remember` | Composite memory write facade routing by `(scope, kind)` to `relatum`, `libellus`, `mnema`, or `praxis` |
| `harness_recall` | Hybrid deduplicated recall facade across `relatum`, `libellus`, `mnema`, `praxis`, and `adsertio` |
| `harness_ask` | Natural-language tool router returning up to 3 tools with input schemas, `how` instructions, `harness_call` syntax for unlisted tools, and negative-trigger `do_not_use_for` -> `route_to` redirection |
| `harness_call` | Active when `listed_tools` is set: invokes any enabled unlisted backend tool (`{tool, arguments}`) with full job watching, seal feeding, usage accounting, and error fidelity |
| `harness_template` | Renders all 8 Role Kernels (`coordinator`, `scout`, `analyst`, `debugger`, `builder`, `runner`, `critic`, `steward`), 3-Lens Verification Council templates (`verify_tracer`, `verify_breaker`, `verify_simplifier`), `scout_brief`, and templates (`reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`), optionally composed with Relatum `domain_packs` and Chisel's `verification_contract` |
| `harness_lint_brief` | Estimates files and approximate tokens (`bytes / 4`), runs static anti-smuggling lint (mocks/stubs/synthetic fixtures/waivers/liveness-only checks), and verifies H2 `#L<start>-L<end>` seam handoff index line ranges |
| `harness_brief` | Fresh `<800`-token compact repo brief (or `markdown: true` `<1,000`-token portable export; `verbose: true` full brief) |
| `harness_init` | Initializes any missing `.swarmnotes`, `.libellus`, `.adsertio` stores in one call |
| `harness_measure` | Lead-only observational summary of sub-agent runs (tokens, turns, wall time, end states, with-vs-without backend median table); omitted from sub-agent allow-lists and blocked for sub-agents by `PreToolUse` hooks and sub-agent env checks |

Backend tools appear as `<backend>_<tool>` (for example `stele_find_references`, `chisel_diff_impact`, `probatio_mutate_diff`, `adsertio_claim`, `hub_acquire_lock`, `relatum_new`, `libellus_note`, `sigillum_verify`, `vigil_stale`, `mnema_recall`, `atlas_query_subgraph`, `praxis_select`, `certum_verify_diff`, `limes_scan`, `bilanx_run`, `fabrica_probe`, `legatus_dispatch`).

### Lifecycle Automation Highlights

- **Compaction resilience:** `PreCompact` requests a `## Not yet recorded` tail; `PostCompact` saves new items as Libellus `finding` notes tagged `from-compact` (handling Libellus 1.8 partial batches and keeping long lines whole in `body`).
- **Decision & rules stop checks:** Stops once on unsaved edits to `brief.nudge_paths` (config/rules/agent defs); stated decisions without a save/commit inject a zero-extra-turn reminder on the next prompt rather than blocking Stop.
- **Hidden token thresholds:** `templates.plan_tokens` (300,000) and `templates.handback_tokens` (350,000) are enforced externally without ever displaying raw token counts/percentages to agents.
- **Sub-agent states, in one set of words:** running, paused (waiting on its own background run), handed back, stopped. A hand-back is saved to `.swarmwork/handbacks/<time>-handed-back-<slug>.md` (one header line, then the report; `index.tsv` beside it) and the lead's line names it, the claims Adsertio recorded from its `verified:` lines, and what the agent left behind (its processes still running, from Vigil, and its worktree's uncommitted files). A paused agent saves nothing and the lead hears once that it paused. The host's compaction summaries and session recaps are saved as `...-compaction-summary-...` and `...-session-recap-...`, never announced as hand-backs. Agents that handed back or were stopped leave the quiet list. At four fifths of its hand-back line a sub-agent is told to start nothing new and commit what it has.
- **Brief budget safety:** Start hooks strictly cap output at 9,500 chars (under Claude Code's 10,000-char preview threshold), keeping whole lines/sentences and never leaving orphaned headings.
- **CoordinationHub integration:** Registers `main` as root agent at session start, gates `Write`/`Edit`/`MultiEdit`/`NotebookEdit` via `coordinationhub gate` (~20 ms) against the edited file's own repository, seals Libellus/Relatum writes in write order (`open` / `done` / `superseded`), and renders `## Plan` and `## Open work` (re-verified live against Libellus/Relatum notes).
- **External storage & `.git/info/exclude`:** Keeps rebuildable caches — Stele (`STELE_CONTEXT_STORAGE_DIR`), Probatio (`PROBATIO_CACHE_DIR`), Atlas (`ATLAS_DIR`), Certum (`CERTUM_CACHE_DIR`), and Limes (`LIMES_CACHE_DIR`) — in the OS cache folder, durable project data — Chisel (`CHISEL_STORAGE_DIR`), Trammel (`TRAMMEL_DB_PATH`), CoordinationHub (`--storage-dir`), Praxis (`PRAXIS_DIR`), Bilanx (`BILANX_STORE_DIR`), and Legatus (`LEGATUS_DIR`, plus `LEGATUS_RUNS_FILE` and `VIGIL_GROUPS_FILE`) — under `~/.mem-harness/projects/<repo>-<hash>/` (overridable via `MEM_HARNESS_HOME`, `MEM_HARNESS_DATA_DIR`, `MEM_HARNESS_CACHE_DIR`), and Mnema globally under `~/.mnema` (`MNEMA_HOME`), propagating all store env vars (`MEM_HARNESS=1`, `MEM_HARNESS_TOOL_PREFIX`) to child servers/commands (so Adsertio resolves externalized sibling receipts automatically) and writing store ignores (including `.atlas`, `.praxis`, `.certum`, `.limes`, `.bilanx`, and `.legatus`) into `.git/info/exclude`.
- **Praxis lifecycle hooks (`brief.praxis_mode`):** Configurable as `"off"`, `"shadow"` (default), `"canary"`, or `"autonomous"`. At `SessionStart` / `SubagentStart`, queries `praxis select` (strictly capped inside the 9,500-char brief budget; omits the Praxis brief block when nothing is selected) and binds `(episode_token, injected_lessons)` per `(session, agent_id)`. At `Stop` / `SubagentStop`, invokes `praxis ingest --from-siblings` (passing `TRAMMEL_DB_PATH`, or `--terminated-abnormally` on failure/timeout, with `--shadow` in shadow mode; skips empty turns with no edits, commits, failures, or injected lessons, and skips `distill`/`evaluate` when ingest returns `kept: false`). Missing `praxis` binaries degrade silently with zero hook errors and zero Stop blocking.

### Configuration (3 Layers)

1. **User layer:** `$MEM_HARNESS_CONFIG` (must be absolute), else `~/.mem-harness/harness.json`, else built-in config. Sole layer allowed to configure `backends`, `stores`, `brief_sections`, `routes`, `templates`, and `server_name`. On Windows PowerShell 5.1, save UTF-8 explicitly (`mem-harness print-config | Set-Content -Encoding utf8 $HOME\.mem-harness\harness.json`) — never `>`, which writes UTF-16.
2. **Project overlay (`<project>/.mem-harness/harness.json`):** Restricted strictly to `profile`, `brief`, `main_agent`, and `listed_tools` (security boundary so untrusted repos cannot inject commands or prompt prose).
3. **Environment overrides:** `MEM_HARNESS_PROFILE` (`lean` default, or `full`), `MEM_HARNESS_SHORTLIST=1` (activates the curated short list), `MEM_HARNESS_HOST` (`agy` | `claude` | `generic`), `MEM_HARNESS_HOME` / `MEM_HARNESS_DATA_DIR` / `MEM_HARNESS_CACHE_DIR` (external store base dirs), `MEM_HARNESS_WORKSPACE_ROOTS` (operator-approved non-git workspace roots), `MEM_HARNESS_ALLOW_HOME_ROOT=1` (operator-only `$HOME` override), and `MEM_HARNESS_NO_WARM=1` (disables background indexer pre-warming).

Key `brief` settings (allowed in user or project config): `budget_chars` (`8000`), `nudge_on_stop` (`true`), `nudge_when` (`"rules"` | `"edits"`), `nudge_paths`, `decision_words`, `save_paths`, `save_unrecorded_on_compact` (`true`), `protected` (`[]`), `coordinator_non_ic` (`false`), `conditional_activation` (`true`), `praxis_mode` (`"off"` | `"shadow"` | `"canary"` | `"autonomous"`, default `"shadow"`), `context_check` (`true`), `feed_spend` (`true`), `ask_handback` (`true`), `quiet_minutes` (`30`), `first_edit_hint` (`true`), `save_handbacks` (`true`), `handbacks_keep` (`200`), `handbacks_days` (`30`).

Shortlist example in `.mem-harness/harness.json`:

```json
{ "listed_tools": "curated" }
```

Or a custom list / prefix globs:

```json
{ "listed_tools": ["vigil_*", "libellus_note", "libellus_get", "libellus_board", "relatum_new", "relatum_get"] }
```

Note: `harness_call` is never included in read-only allow-lists (`read-only-tools` / `allow_list`) because it can reach write tools; add needed read-only tools explicitly to `listed_tools`.

### Adding Third-Party Stdio MCP Servers

Add an entry to `backends` in your user `harness.json` (`handshake_s`, `call_s`, `env_pass`, `keep_children`, `storage`, `hide_tools`, `only_tools`). Remote servers connect via a stdio bridge (e.g. `mcp-remote`).

### Roll Back

Restore the `.bak-mem-harness-*` backups of `~/.claude.json` and `~/.claude/settings.json` (or run `claude mcp remove --scope user mem-harness`, remove `mem-harness hook` entries, and re-add individual servers).

### Build, Lint & Test

```sh
cargo fmt --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --release --locked
```

See [AGENTS.md](AGENTS.md) for the complete AI agent reference and [DESIGN.md](DESIGN.md) for detailed architecture and contracts. MIT licensed.
