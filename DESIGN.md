# Mem-Harness design

A harness around Claude Code and Antigravity (AGY) that fronts nineteen std-only Rust tools (14 core + 5 optional Phase 5) as one MCP
server and one set of hooks. Goal: less drift and hallucination, lazy-spawn speed, and
memories that survive compaction.

## Rules for all code here

- **Zero dependencies.** Every crate's `[dependencies]` holds only path deps on
  sibling crates in this workspace. No crates.io. std only, except the few
  OS calls std lacks (signal a process group, Linux subreaper; on Windows a
  job object and not handing our std handles to children), declared by
  hand in `mh-sys` against the C library and kernel32 std already links.
  No other crate uses `unsafe`.
- Rust 1.83+, edition 2021. `cargo fmt`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test` must pass.
- JSON goes through `mh-json` (`Value`, `parse`, `to_json`). Numbers keep their
  source text: pass request ids and arguments through unchanged.
- Fail loudly: a tool that is missing or broken is reported with a fix, never
  read as empty.

## Crates

| Crate | Job |
|---|---|
| `mh-json` | strict JSON value, parser, writer |
| `mh-core` | `Config` (harness.json: backends, ownership table, routes), `identity`, `project` (root, `find_command`) |
| `mh-backend` | `Backend` trait + `stdio::StdioBackend` (spawns one suite tool's MCP server) |
| `mh-adapters` | native readers of tool stores; `relatum` notes and the `relatum:` evidence pointer |
| `mh-hooks` | Claude Code hook handling, the merged compaction brief, `ready` (readiness checks), `hub` (the write gate, root registration, the plan section) |
| `mh-proxy` | the MCP server Claude Code talks to; fronts every backend plus native tools; uses `mh-hooks` for readiness and store lookups |
| `mh-sys` | the only OS calls: `signal_group`, `signal`, `become_subreaper` (Linux), `descendants` |
| `mem-harness` | the binary: `mcp`, `hook`, `brief`, `init`, `ownership`, `doctor`, `gate`, `measure`, `read-only-tools`, `used-tools`, `env`, `projects`, `install`, `print-config` |

`mh-core` also holds `inbox` (finished-job records) and `usage` (calls per
session): the proxy writes both, the hooks read them.

## Ownership (decided 2026-11-26)

`crates/mh-core/default-harness.json` is the single source. Each backend's
`*_DISABLE` env var is computed from it (`Config::backend_env`).

- locks, messages: CoordinationHub (`hub`)
- task board: Libellus board (hub `tasks` off)
- sub-agent registry: the host (hub `spawn` off)
- rules (constraints, conventions): Relatum notes only (Trammel constraint tools off)
- private notes: Libellus (Stele `notes`, `kv` off); shared notes: Relatum
- per-file change journal: Wikifier; per-plan handoff notes: Trammel
- claims: Adsertio, plus a `relatum:` adapter
- cross-project semantic memory: Mnema (global `~/.mnema` store)
- macro architecture knowledge graph: Atlas (rebuildable cache via `ATLAS_DIR`)
- autonomous External-RSI lesson lifecycle & reusable oracles: Praxis (durable data via `PRAXIS_DIR`)
- optional Phase 5: formal verification (`certum`), trust-boundary TCB axiom ledger (`limes`), differential equivalence & property/fuzz oracle (`bilanx`), offline toolchain probe, baseline & SecOps/SPDX auditor (`fabrica`), and strictly lead-only stratified cross-model dispatch (`legatus`)

## Naming

Exposed tool name = `<backend>_<tool>`, after stripping the backend's own
prefix (`relatum_get` stays `relatum_get`; hub `acquire_lock` becomes
`hub_acquire_lock`). See `Config::exposed_name`. Native harness tools are
`harness_*`.

Every server (`Config::launch`) and every command the harness runs
(`Config::command_env`, applied by `mh_hooks::set_child_env` and
`set_program_env`) gets `MEM_HARNESS=1` and `MEM_HARNESS_TOOL_PREFIX`, the
text before a tool's own name in its exposed name (`Config::tool_prefix`:
`<backend>_`, or empty when `strip_prefix` is `<backend>_`). A
`strip_prefix` of another shape has no such prefix, and the variable is not
set. A command is matched to its backend by the program of the backend's
`ready` command. Every server also gets every backend's store variable, so
Adsertio reads `trammel:` and `chisel:` evidence from the stores the harness
keeps outside the project.

Agent identity: `main` for the main session; sub-agents
`identity::subagent_name(agent_type, agent_id)` (the Libellus 1.4 scheme), used
for every tool.

## Config layers and extension points

`Config::load` reads three layers. The user's own file
(`$MEM_HARNESS_CONFIG`, which must be absolute, else
`~/.mem-harness/harness.json`, else the built-in one) is the only layer that
may name commands, hide tools or write text the model reads (`routes`,
`templates` and `server_name` included). The project's
`.mem-harness/harness.json` is an overlay limited to `PROJECT_KEYS`
(`profile`, `brief`, `main_agent`, `listed_tools`), because Claude Code may
open any repository. `listed_tools` is there because it carries no text and
can only hide tools from the list (see The short list). `$MEM_HARNESS_PROFILE`
is applied last.
Every problem is an `Err`, never a panic.

Adding things without code:
- a stdio MCP server is a `backends` entry. It may set `handshake_s`,
  `call_s`, `env_pass` (a restricted environment), and `hide_tools` /
  `only_tools`, which the proxy enforces whatever the server honours;
- a brief section is a `brief_sections` entry (`parse: text` for any CLI);
- a store for `init` is a `stores` entry;
- a backend's own store goes outside the project with its `storage` setting.

## Where backend stores live

No backend store is written into the repository (`mh_core::storage`). A
backend whose tool would make a folder there by default has a `storage`
setting: the variable or flag the tool already reads for its store, and
whether the store is a `cache` (rebuildable) or `data` (lost work if
deleted). The harness gives it `<base>/<project id>/<backend>`:

- `cache`: the OS cache folder (`~/Library/Caches/mem-harness`,
  `$XDG_CACHE_HOME/mem-harness` or `~/.cache/mem-harness`,
  `%LOCALAPPDATA%\mem-harness\cache`). Stele's code index, Probatio's mutant
  cache (`PROBATIO_CACHE_DIR`), Atlas's architecture graph (`ATLAS_DIR`),
  Certum's proof cache (`CERTUM_CACHE_DIR`), and Limes's TCB cache
  (`LIMES_CACHE_DIR`), all rebuildable if the system clears them.
- `data`: `~/.mem-harness/projects`. Chisel (test results and issues, not
  only analysis), Trammel (plans), CoordinationHub (locks, messages),
  Praxis (`PRAXIS_DIR`, causal lesson WAL and verified oracle ledger),
  Bilanx (`BILANX_STORE_DIR`, differential corpus and reproducers), and
  Legatus (`LEGATUS_DIR`, dispatch ledger `runs.jsonl`).

The project id is the folder name and an FNV-1a hash of the canonical path,
so checkouts and worktrees never share a store, and nothing depends on git.
`project.json` in each project folder names the path; `projects move` and
`forget` act on it, and `move` checks every target before moving anything.
The location is decided in one place, the harness config, and given to
every way the harness starts a tool: `Config::launch` for the MCP servers,
`Config::storage_env` for commands it runs itself (the brief's `chisel
issues`, through `mh_hooks::set_child_env`), and `mem-harness env` for a
shell. The tools themselves are unchanged: each already takes the setting.

`git_exclude` names every store folder a tool might still write (and the
opt-in memory stores, which must never be committed either). At each start
the harness keeps a marked block of them in `<git common dir>/info/exclude`,
found by reading `.git` and `commondir` files (no git process), so it covers
every worktree. Lines outside the block are never touched. In a linked
worktree (`.git` is a file whose folder has a `commondir`) that file is the
main repository's, which nothing in the worktree shows changed: the first
time the block is added there (not when it is rewritten),
`storage::ensure_git_exclude_noted` returns the line "Added tool-store
ignores to `<common>/info/exclude`, shared by every worktree of this repo",
and the process that wrote it (a hook or the MCP server, whichever starts
first) keeps it in `<harness folder>/setup-notes`. The next session start
takes the file (renamed first, so two readers never both print it) and puts
its lines under `## Setup`, once.

A new backend kind (for example local HTTP) is a name in `KNOWN_KINDS` plus
an arm in `mh_backend::build`. Its own settings are read from
`BackendSpec::raw`, so `BackendSpec` does not change. HTTPS would need a TLS
dependency, which the zero-dependency rule excludes; use a stdio bridge.

## Readiness (contract C1)

`mh_hooks::ready::check(cfg, root)` runs every backend's `ready.command`
at once, each under `ready.timeout_s`, in the project, with the
environment `Config::launch` gives its server and its store flag when the
store is passed as one. Before that it runs `<cli> --version`; a version
older than `ready.since` is `unknown` without sending `ready` (an older
tool may take the word for something else: Trammel 4.5.1 runs it as a plan
goal). One JSON line with a boolean `ready` is the answer; anything else
is `unknown: upgrade <tool> to <since> or later`, with the tool's own
first line of output. Summaries and fixes are clipped to 200 bytes with
control characters dropped. `harness_status` (each call), `mem-harness
doctor` and the brief use it.

A map behind HEAD (0.12.0). Chisel 0.27, Wikifier 5.8 and stele-context
2.7 report it `ready` with `fix: null` and the distance in the summary,
because their next read catches up first and says so in that answer
(Chisel `map_refreshed` / `map_age`, Wikifier `map_refreshed`, also on an
error reply, stele `index_refreshed` / `index_behind`). The brief's
`start::ready_lines` takes the `; `-part of such a summary that says it
(`behind`, `changed since`, `changed on disk`, `HEAD is now`, `the next
lookup`, `the next read`), drops Chisel's `analysed at X, HEAD Y` hashes,
and shows `- <tool>: ready, <that part>`; nothing the harness writes asks
for `chisel_update`, `stele_index` or `update_maps` for it. An older tool's
`stale` (a manual update is still needed there) keeps its line and fix.
The proxy passes these fields through untouched; none is a `job_id`, so
none starts a watch (Chisel's `auto_update_job_id` is its own; stele's
`building` answer for a long refresh is `isError` with a `job_id`, like
its first index, and the agent is told to call `job_status` itself).

## Read-only subset (contract C4)

`Catalog::read_only` lists the exposed tools marked
`annotations.readOnlyHint: true`, by backend (`harness` for the native
ones). A backend that lists tools but marks none (true or false) is
`unknown: upgrade ...`. `ReadOnly::allow_line` is `tools: Read, Glob,
Grep, mcp__<server_name>__<tool>, ...`: single names, since the permission
system refuses the server wildcard in an agent definition.

With a short list, the allow-list names only listed tools: an agent can
call only what Claude Code was shown, so naming an unlisted tool admits
nothing, and `harness_call` (not read-only) would admit every tool. The
read-only tools the list hides are `ReadOnly::not_listed`;
`not_listed_line` (the count, the first 8 names, the fix: add them to
`listed_tools`) goes in `harness_status.read_only_not_listed`, a `#` line
of `read-only-tools` and a `doctor` warning; `read-only-tools --json`
gives the whole list. Keeping read-only tools out of the hiding was
rejected: about half the tools are read-only, so the list would stay long.

The seeded-fault class (0.12.0; field report of 2026-12-11: seeded faults
are the best review technique and reviewers did them by hand because
Probatio was not on their list). `catalog::SEEDED_FAULT_TOOLS` names the
tools a lane reviewer needs that are not read-only, each with what it
writes: Probatio's `mutate_diff` (its out folder in the worktree and
mutant trees in Probatio's cache when given `worktree_root` and
`targetDir`; without them the baseline runs in the package), `mutate_patch`
(mutant trees in the cache; with `faults` also the worktree's
`.probatio/faults/`) and `cancel_job` (nothing). `ReadOnly::seeded` holds
those that are on and listed; `reviewer_line` is `allow_line` plus them.
`allow_line` stays read-only. `harness_status` and `read-only-tools
--json` give `reviewer_allow_list` and `seeded_fault_tools`; the text form
prints the reviewer's line second, with one `#` line per tool saying what
it writes. A class of its own rather than a wider read-only line: a
definition built from `allow_list` must keep meaning "writes nothing".

## Jobs and the inbox (contract C6)

After a backend reply reaches the client, the proxy reads its payload
(`structuredContent`, else the first text item that is a JSON object).
Probatio 0.12 answers a finished job with two text items, the table first
and the JSON second; the reply is passed on unchanged and the payload is
the JSON item, never the table (a test holds both, through `harness_call`
too).
A top-level `job_id` whose `status` is absent, `queued`, `running`,
`pending` or `started` is watched: a thread calls the backend's own
`job_status` with `{job_id, waitSeconds: 600}` (`Options::job_wait_s`)
until the status is `completed`, `failed`, `cancelled` or `not_found`
(older words such as `done` and `error` are mapped). An answer that comes
back at once is not repeated sooner than `Options::job_poll`. A
`job_status` that refuses `waitSeconds` is asked without it; after three
unreadable answers, or `Options::job_max` (6 h), the record says
`unknown`. When the job ends, `mh_core::inbox::write` puts one record in
`<data>/<project id>/_harness/inbox/<backend>-<job id>-<hash>.json`:
`backend`, `job_id`, `tool`, `status`, `failed`, `summary`, `status_tool`,
`started_at`, `ended_at`. `failed` is true for `failed`, `not_found` and
`lost`; `inbox::read` puts those first.

- The agent's own `job_status` seeing the end, or its `cancel_job`, marks
  the job collected: no record is written, and one already written is
  removed.
- A backend's exit (`BackendEvent::Exited`) or a failed status call
  (`Unavailable`) records its open jobs as `lost`.
- At shutdown the watchers are cancelled and every open job is recorded
  as `lost` (its server is stopped with the session).
- A call the client cancelled is not watched (its reply is not sent).

## Usage counts

Every answered `tools/call` is counted under its backend (`harness` for the
native tools): calls, errors (`isError` or a JSON-RPC error) and calls per
exposed tool. `mh_core::usage::save` writes `_harness/usage/<start
ms>-<pid>.json` at start, at most every `Options::usage_every` (60 s) while
calls come in, and with `ended: true` at shutdown; the newest 20 are kept.
`usage::previous` is the newest ended session. MCP does not say which
agent made a call, so the counts are per session. A `harness_call` is
counted once, under the tool it ran. `usage::tool_totals` adds the calls
per tool over sessions (`harness_*` left out) for `mem-harness used-tools`,
which reads the newest `--sessions N` (default all kept) and prints the
setting of the top `--top N` (default 12).

## Native tools

`harness_status`, `harness_ask`, `harness_lint_brief`, (when
`templates.texts` has any) `harness_template` and (when `listed_tools` is
set) `harness_call` are built into the proxy (`server::builtin_defs`); `harness_brief` and `harness_init` come from the
binary as `NativeTool`s. `harness_ask` scores each route's `question` and
`phrases` by shared words (lower case, stop words dropped, `-ing`, `-ed`,
`-es`, `-s` stripped from longer words; a phrase found whole scores more)
and returns up to three of the matching routes' tools that are in the
catalog, with their schemas. A route may name a harness tool: "is the
index or map up to date" goes to `harness_status` (then `stele_doctor`,
`chisel_stats`; its `how` names `wikifier_health` too and says the read
tools refresh a map behind HEAD themselves and say so); such a route is
left out of the server's instructions, whose first line already names
`harness_status`. `harness_template` fills `{tool}` with the
exposed name when it is in the catalog and drops the line otherwise.
`harness_lint_brief` takes path-like tokens (a `/` or `\`, or `name.ext`),
with `:12`, `:12-40` or `#L12-L40` ranges, that are files under the project
(folders are listed, not counted), and estimates tokens as bytes / 4.
When a store tool (a `stores` entry's `tool`) answers `isError` and its
store is absent, the answer gains a line naming `harness_init`.

## The short list (`listed_tools`)

A field report (2026-12-09): about 150 tools are listed every session, the
lead used six, and their schemas are gone after a context cut. The setting
is a list of exposed names or `<prefix>*` (letters, digits, `_`, `-`; one
`*`, last; at most 200; a `mcp__...` full name is refused with the bare
name), in the user's config or a project file (the project's replaces the
user's). `null` or absent is no short list.

- `Catalog::build` keeps two lists: `tools`, every tool that is on (what
  `harness_ask`, `harness_call`, the read-only subset and the counts see),
  and `listed`, what `tools/list` returns: natives always, a backend's
  tool when `Config::short_listed` matches its exposed name. The list is
  asked only about names already exposed (after ownership, profile,
  `disable`, `hide_tools`, `only_tools`), so it can never add one.
  `Catalog::json` is `listed`'s, so `notifications/tools/list_changed` is
  sent only when a listed tool comes or goes. The setting itself is read
  once at start, so it never changes the list while the server runs.
- `harness_call {tool, arguments}` is unwrapped at the top of `on_call`:
  the name and arguments become the tool's own (absent or `null`
  arguments are `{}`, as for a direct call; `_meta` and the request id are
  the call's), and the rest of the path is the direct call's: the fetch of
  a starting or failed backend, the in-flight id and its cancel token, the
  count under the tool's name, the job watch and collection, the seal
  feed, the `harness_init` hint, and the -32602 "unknown tool" error for a
  tool that is off. A `harness_call` without a `tool`, or naming itself,
  is an `isError` result with the fix, counted as `harness_call`.
- `harness_ask` adds `not_listed` (the `harness_call` to make) to an
  unlisted tool, and puts first any unlisted tool whose exact name is in
  the question. Without a short list nothing is unlisted, so its answers
  are as before.
- The instructions' `harness_ask` sentence becomes "Unsure which tool, or
  it is not listed? ... harness_call {tool, arguments} runs one not
  listed." With the built-in config two route lines give way to it under
  `INSTRUCTIONS_MAX` (`harness_ask` still has every route).
- `Catalog::unmatched` reports each entry that matches no tool that is on:
  under a backend that has not listed its tools (still starting, failed)
  it says so; else "matches no tool that is on in <backend>", "names no
  backend", or, for `harness_*`, that those are always listed.
  `harness_status.tools` is `{listed, on, listed_tools, unmatched}`
  (`Catalog::listing_value`); `doctor` prints the same as lines.

Measured on Windows, debug build, the built-in config with all eleven
backends installed (profile `lean`): `tools/list` is 139,655 bytes for 157
tools; with a twelve-tool list, 16,297 bytes for 19 (the 12 and the 7
harness tools); with `[]`, 3,547 bytes for the 7. Measured again for
0.12.0 with this round's tool releases (release build; the size does not
depend on the build); 0.11.0 measured 135,062, 16,994 and 3,581.

## Contracts between crates

```rust
// mh-backend (written)
pub trait Backend: Send + Sync {
    fn name(&self) -> &str;
    fn start(&self) -> Result<(), CallError>;
    fn status(&self) -> BackendStatus;
    fn list_tools(&self) -> Result<Vec<Value>, CallError>;
    fn call_tool(&self, tool: &str, arguments: Value, meta: Option<Value>, cancel: &CancelToken) -> Result<Value, CallError>;
    fn shutdown(&self);
}
pub fn build(spec: &BackendSpec, env: Vec<(String, String)>, project: &Path, sink: EventSink) -> Result<Arc<dyn Backend>, String>;

// mh-proxy
pub struct NativeTool { pub def: Value, pub run: Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync> }
pub fn serve<R: BufRead, W: Write + Send + 'static>(cfg: Config, project: PathBuf, natives: Vec<NativeTool>, input: R, output: W) -> Result<(), String>;
pub fn serve_with<R, W>(cfg: Config, natives: Vec<NativeTool>, make_backends: impl FnOnce(EventSink) -> Vec<Arc<dyn Backend>>, input: R, output: W) -> Result<(), String>;
#[non_exhaustive] pub struct Options {
    pub retry_timer: bool,          // true
    pub project: Option<PathBuf>,   // readiness, lint_brief, store hints; serve sets it
    pub data_dir: Option<PathBuf>,  // inbox and usage; serve sets inbox::harness_dir
    pub job_wait_s: u64, pub job_poll: Duration, pub job_max: Duration, pub usage_every: Duration,
}
pub fn serve_with_options<R, W>(/* serve_with's arguments */, opts: Options) -> Result<(), String>;
pub fn read_only(cfg: &Config, natives: &[NativeTool], backends: &[(&str, &[Value])]) -> ReadOnly;
pub fn listing(cfg: &Config, natives: &[NativeTool], backends: &[(&str, &[Value])], down: &[(String, String)]) -> Value; // harness_status.tools

// mh-hooks::ready
pub struct Readiness { pub backend: String, pub cli: String, pub ready: Option<bool>, pub state: String, pub summary: String, pub fix: Option<String>, pub version: Option<String> }
pub fn check(cfg: &Config, root: &Path) -> Vec<Readiness>;   // config order; .line() for one line

// mh-core::inbox / usage
pub fn harness_dir(root: &Path) -> Option<PathBuf>;  // <data>/<project id>/_harness
pub fn inbox::dir(harness: &Path) -> PathBuf; pub fn inbox::take(dir: &Path) -> Vec<Record>; // Record::line()
pub fn usage::dir(harness: &Path) -> PathBuf; pub fn usage::previous(dir: &Path) -> Option<Session>; // Session::line()

// mh-adapters::relatum
pub struct Note { pub id: String, pub kind: String, pub summary: String, pub status: String, pub superseded_by: Option<String>, pub tags: Vec<String>, pub author: Option<String>, pub updated: Option<String>, pub body: String }
pub fn store_dir(project: &Path) -> Option<PathBuf>;           // $SWARMNOTES_DIR, else nearest .swarmnotes at/above project
pub fn read_note(store: &Path, id: &str) -> Result<Option<Note>, String>;
pub fn list(store: &Path) -> Result<Vec<Note>, String>;
pub fn active_rules(store: &Path) -> Result<Vec<Note>, String>; // kind constraint|convention|decision, status active, newest first

// mh-hooks
pub fn compose_brief(cfg: &Config, project: &Path, agent: &str) -> String;
pub fn run_hook(cfg: &Config, project: &Path, event: &str, stdin: &str) -> Result<String, String>; // the hook's stdout

// mh-hooks::hub
pub fn gate(cfg: &Config, project: &Path, stdin: &str, state: &Path, run: &Runner) -> String;   // PreToolUse stdout
pub fn register_main(cfg: &Config, project: &Path, run: &Runner) -> Option<String>;            // a Setup line on failure
pub fn plan_lines(label: &str, res: Result<CmdOut, String>, subagent: bool) -> Option<Vec<String>>;
pub fn store_flag(cfg: &Config, program: &str, root: &Path) -> Vec<String>;                   // ["--storage-dir", dir]
```

## Hooks

A hook is a program, not the model, so it cannot write down what only the
model knows. Each event does what a hook can do (`mh_hooks::memory`):

| Event | `mem-harness hook` | Does |
|---|---|---|
| SessionStart (startup, resume, clear, compact) | `session-start` | injects the brief, with a fresh readiness check (saved to `_harness/ready.json`), the jobs that ended and last session's calls; on startup and resume drops the session's sub-agent records; registers `main` with the hub as a root agent, beside the brief |
| PreToolUse (`Write\|Edit\|MultiEdit\|NotebookEdit`) | `pre-tool` | asks `coordinationhub gate` of the file's own project and passes its deny through (Ownership and integrity below); `{}` for any other tool, with no work |
| UserPromptSubmit | `prompt-submit` | records the working tree's snapshot as the main agent's baseline; prints the jobs that ended and quiet sub-agents, else `{}`; never fails |
| PostToolUse | `post-tool` | a sub-agent: its last-seen time; the main agent: jobs that ended, quiet sub-agents; every agent: the context figures, once each, and the first-edit hint, once; `{}` otherwise; no command, no `prepare` |
| SubagentStart | `subagent-start` | injects the sub-agent's name, its role card and its brief (saved readiness); records the sub-agent's baseline snapshot and its last-seen time |
| PreCompact | `pre-compact` | prints instructions for the summary: end with `## Not yet recorded`, one `- <kind>: ...` line per unsaved decision, dead end, question or result |
| PostCompact | `post-compact` | saves those lines as Libellus notes for `main`, tagged `from-compact` (`brief.save_unrecorded_on_compact`) |
| Stop, SubagentStop | `stop`, `subagent-stop` | feeds new requests to `libellus spend --stdin`; asks once to save after a turn that changed configuration or rules and saved nothing (or any edit, `nudge_when: edits`); a main-agent turn that only stated a decision leaves a note in the session's state folder, said once by the next UserPromptSubmit; asks a builder for its Claims and Untested lines (unless the hub has a `done` seal of its own made since it started); the main Stop also delivers ended jobs and quiet sub-agents; SubagentStop saves the hand-back and drops the sub-agent's last-seen record, except at a stop to wait on its own background work, which does only the spend feed and restarts its quiet record from the stop with the tasks it waits on; `stop_hook_active` lets it stop the second time (`brief.nudge_on_stop`) |

Hook outside reach goes through `hook::Deps` (commands, readiness, the
harness folder, the state folder, the spend feed), so tests never touch
`~/.mem-harness` or run a real tool.

**Readiness in the brief** (`mh_hooks::start`). Ready backends share one
`ready:` line; ready with a missing store is "store made by the first
write"; not ready with state `missing` is "builds on first use" (Chisel
0.26: its first call analyses); other states get `Readiness::line()`;
tools older than `ready.since` share one line. A store whose backend is
ready is left out of "call harness_init". Without a saved readiness check
(a sub-agent's brief with no session start in the last 6 hours) a missing
store is "made by the first note, rule or claim; harness_init only if that
call fails": the tools make their stores on the first write since 0.6.0,
and the old "call harness_init" line sent agents to a step they did not
need. A tool's `summary` and `fix` are kept whole up to 1000 characters
(`harness_status` shows them); the brief shows a summary of at most 200
characters, cut at a sentence end naming `harness_status`, and a longer
`fix` not at all (a call cut short is wrong), naming it.

**Saved readiness states no figure** (0.12.0, field report 2026-12-11
F3). The briefs that do not run a check (a sub-agent's, `harness_brief`,
`mem-harness brief`) read `_harness/ready.json` (`start::load_ready_aged`,
up to `READY_MAX_AGE`, 6 hours) and pass its age in `Extras::ready_age`;
`start::cached_ready_lines` then puts a map behind HEAD in the `ready:`
list without its distance, shows an older tool's `stale` with its fix but
not its summary (it names commits), and ends with "- Readiness as of the
session start <age> ago: a map behind HEAD is brought up to date by the
next read call; harness_status asks now." A count or hash from the saved
check was stale as current after one commit. The live paths keep the
figures: `harness_status`, `doctor`, and the session start, which has just
asked. Asking again at a sub-agent's start was not taken: the eleven
`ready` commands are the larger part of the session start's 230 to 260 ms
on this PC, against about 160 to 190 ms for a sub-agent's whole start.

**Whole lines or none** (`mh_core::text`, field report of 2026-12-09,
item 4 of its second entry). Every text the harness puts on one line of a
brief (an error, a rule's or claim's summary, a log heading, a refused
store, a plan's objective or next step, a seal, a readiness summary) is
shown whole when it fits its room; else cut after the last sentence or
clause end that fits (`.`, `!`, `?`, `;` before a space), with "(cut;
<call> gives the rest)"; else left out with "(too long to show; <call>
gives it)". Nothing ends inside a word. A section that does not fit drops
whole lines (`assemble`, as before). The brief's heading is never printed
alone: with no section at all the brief is empty, and when no section fits
the budget one line under the heading says so. At every budget no `##`
heading is followed by another heading or by the end, the `#` heading of
the brief is followed by a `##` section (the first section, Setup, keeps
its floor when not all can show, so the brief's heading is never followed
straight by Libellus's own `#` heading), and a "(trimmed; call T for the
rest)" pointer stands under a heading of T's section: a cut never ends on
a heading, and a section whose own heading does not fit gets one line that
names it instead, `- (trimmed: "Claims unverified or refuted" not shown;
call adsertio_view for it)`. The footer "Verdicts and
rules above were read just now ..." is printed only when a Relatum rule or
an Adsertio claim is shown above it (`Section::facts`). The tools' own summaries are at most
200 characters (Relatum, Libellus, Adsertio), so a cut there is for a
damaged note.

**Under the hook text limit** (`hook::fit_reply`, `hook::BRIEF_ROOM`).
Claude Code keeps a hook's `additionalContext` or `systemMessage` of more
than 10,000 characters (JavaScript length: UTF-16 units) in a file and
shows the model the path and a 2,000-character preview, without asking it
to read the file; there is no setting to raise it. So the session-start
brief (every source: startup, resume, clear, compact) is assembled within
9,500 characters whatever `brief.budget_chars` says (it stays 8,000 by
default, up to 100,000 for `harness_brief` and `mem-harness brief`), and a
sub-agent's brief within 9,500 less its identity line and role card: fewer
whole lines, each section's trim marker naming its tool. Every reply then
passes one guard in `run_hook_with`: a capped field still over the limit
keeps its whole lines that fit and ends with one line saying how many
were left out and that `harness_brief` and `harness_status` have them.
PreCompact's plain stdout is not capped by Claude Code and is not touched.

**Record files and Libellus's state** (`mh_hooks::drift`). Libellus ages
its own lines and says when its state note is older than its newest
decision; it cannot see the project's files. The main agent's brief (and
`harness_brief` for it) gets one Setup line when a record file, a
`brief.save_paths` entry naming one file (`HANDOFF.md`, `ROADMAP.md`,
`DESIGN.md` by default; patterns with `*` are not read), changed more than
24 hours after the newest state note (`kind: context`) of `main_agent`
under `.libellus/agents/<main>/notes/**`, newest by `created` then `seq`
as Libellus orders them. When that note carries `superseded: true`
(Libellus 1.9 retired it: a later note replaced it) there is no current
state and no line; an older state is never taken in its place, as
Libellus's own brief says "none current". In the brief's trim the
Libellus section's head, through the first line under `## Current state`
(`brief::libellus_head`), is kept together: the floor that every section
gets covers it, and a trim that cannot keep it keeps only the first line
and the marker, so the state heading never shows without its state. The notes are listed once and read newest-changed
first, 2 KB each, and the scan stops at the first file older than the best
note's `created` (a note's file is never older than its creation, with 5 s
for disagreeing clocks). It runs on its own thread beside the sections.
Measured on a copy of a live store (331 notes, Windows, release): 1.2 ms
with the files' own times; 13 ms when every file has the same time (a
fresh copy or clone), when it reads them all. A file's change time is what
is compared, so a fresh clone can name a record that did not change.

**Jobs** reach the main agent only: an inbox record does not say which
agent started the job, and a sub-agent blocked on its call gets the result
itself (C6). `inbox::take` returns only the records whose file this
process removed, so two hooks reading at once never both print one.

**Hand-backs on disk** (`mh_hooks::handback`, `brief.save_handbacks`).
A `SubagentHandback` call's `tool_input.message` is saved at its
PostToolUse; else SubagentStop saves the record's last `SubagentHandback`
message (when it is the last tool call), `last_assistant_message`, or the
record's last text, to `.swarmwork/handbacks/<time>-<state>-<slug>.md`
(temp file, rename retried while Windows holds it). The file is one header
line (who, type, description, time, where the text came from) and then the
text (field report of 2026-12-11, item 8: the lead stripped a seven-line
header before filing each; one line is cut by `tail -n +2`).

**An agent's state, in one set of words** (field report of 2026-12-17, Q2,
Q6, Q7): *running*; *paused* (it ended its turn to wait on its own
background run, and is woken when the run ends); *handed back* (its report
reached the lead); *stopped* (its lead stopped it with TaskStop). The
lead's lines, the saved files' names and the quiet list use these words.
`<state>` in a file name is `handed-back`, or, for the host's own summary
agents (SubagentStop with an empty `agent_type` and no record),
`compaction-summary` (the text opens with `<summary>`) or `session-recap`
(any other text). A compaction summary is announced as one ("not a
report, and no agent handed back"); a session recap is saved and not
announced. A paused agent saves nothing; its lead hears once per set of
runs (`<state>/agents/<session>/<id>.paused` holds the ids) that it paused,
has not handed back and that its worktree is still in use, since the
host's own task list may call it "completed". The host sends no
SubagentStop after a `SubagentHandback` call (field records of 2026-12-16)
nor after a TaskStop of the agent, so the PostToolUse of `SubagentHandback`
and the main agent's PostToolUse of `TaskStop` (whose `task_id` names an
agent this session's hooks have seen) take the agent off the quiet list. A
TaskStop the host answered "No task found" only takes it off.

**What an agent left behind.** The lead's line for a hand-back or a stop
adds, when it can read them: the process groups Vigil shows running whose
owner is the agent (`vigil list --session <id> --all --json`: `pgid`,
`command` cut to 60 characters, `age_secs`; three shown, then a count), and
the uncommitted files of the folder it worked in (`git rev-parse
--show-toplevel` then `git status --porcelain` there: the count and the
first three). The folder is the last of these in the end of its record:
the folder of a file it edited or wrote, the folder a shell command moved
to first (`cd X`, `Set-Location X`, `pushd X`, `git -C X`); else the
record's `cwd`, else the stop input's `cwd`. Nothing is stopped or
reverted.

**Claims from a report.** After a hand-back whose report has a line that
starts with `verified:` (any case, after an optional list marker) is saved,
the harness runs `adsertio ingest-report --file <saved file> --author
<agent> --json` (timeout `brief.command_timeout_s`) and the lead's line
adds "claims from its report: N recorded, M unverified": M is the answer's
`unverified` when it gives one, else the recorded claims whose file
carries no evidence. An Adsertio without the command (it exits non-zero)
is skipped without a word. The slug is the `description` of the agent's
`agent-<id>.meta.json` beside its record (lower-case ASCII words joined by
`-`, at most 60 characters, cut at a word end), else the agent's name.
`index.tsv` in the same folder gets one line per file (file, time, agent,
type, agent id, description, source), its header written by whichever hook
creates it (`create_new`); pruning rewrites it without the lines of removed
files (temp file and rename), only when it removed one, so a line appended
in that moment can be lost from the index but never its file or the
lead's line. The lead's line names the type and description.

**Interim stops** (`mh_hooks::background`; field report of 2026-12-10, item
2, and 2026-12-11, item 3). A sub-agent that ends its turn to wait on its
own background work stops (SubagentStop fires) and is woken when the work
reports; Claude Code marks that notification "the result below may be
interim". Such a stop saves nothing, tells the lead once that the agent
paused (see above), skips the stop check (no builder ask, no save nudge: the agent is not done) and
keeps the agent's start time; its quiet spell starts at the stop and its
`<agent>.wait` names the tasks it waits on (see the quiet watch). The agent's own tasks are read from its record's tail (4 MB,
the read the hand-back already made): the entry's
`toolUseResult.backgroundTaskId`, or a line of a `tool_result` that starts
with "Command running in background with ID: X", "Command was moved to the
background (ID: X)", "Command did not complete within its Ns timeout and
was moved to the background (ID: X)" or "Monitor started (task X, expires
in 30m ...". Only a line's start counts, so a grep over records that
quotes those words starts nothing; every line is read because a command
moved to the background after its time limit prints its output first
(field report of 2026-12-17, Q2: a 106-byte "Waiting for the unit test's
build" was announced as a hand-back). Whether one still runs: the stop input's
`background_tasks` (undocumented, the whole session's list; entries `id`,
`type`, `status`), an own task listed `running`; without the list, no
`<task-notification>` with a `<status>` for it in a user entry or a
`queued_command` attachment (a Monitor event has no status), no `TaskStop`
or `KillShell` naming it, no `task_status` attachment with another status,
a Monitor not past its expiry plus 60 s, and not shown `gone`,
`finished` or `expired` by `vigil list --session <id> --all --json` when a
`vigil` backend is configured (3 s; a missing or failing Vigil changes
nothing). The same Vigil list adds a group of class `task` whose `owner`
ends with the agent's id, in a state that has not ended, and that the
record does not show ended (a detached process the agent left wakes
nobody, so it does not count). A doubt goes to "final": a wrong final saves a file as 0.11.0
did, a wrong interim would hold back a report. A `SubagentHandback` call
(PostToolUse marker, or the record's last tool call) is final whatever
still runs. `<state>/agents/<session>/<id>.handback`
holds `source TAB hash TAB file`, so one text is saved once and the stop
check reads the report; it goes when the stop is let through. The lead's
lines go to `<state>/agents/<session>/.lead-news`, taken (renamed first)
by the main agent's PostToolUse and UserPromptSubmit, never at Stop. Claims
are counted from `.adsertio/claims/*.md` headers (`author`, `evidence`),
files older than the agent's start skipped, at most 5000 files.

**Context figures** (`mh_hooks::context`). No text states an agent's own
count, limit or share. At four fifths of the hand-back figure a sub-agent
is told once "start nothing new; build and commit what you have"
(`<temp>/mem-harness/<session>-<agent>.near` marks it told; the main
session is never told). At the hand-back figure a sub-agent is told, without
numbers, to hand back now; its lead (lead news) that it reached the line;
the main session to save and tell the user. At the plan figure only the
lead of a sub-agent hears. Template lines naming `{plan_tokens}` or
`{handback_tokens}` load and are left out. The session record has one
line per content block of a reply, each repeating `requestId`,
`message.model` and `message.usage`. Context = `input_tokens +
cache_read_input_tokens + cache_creation_input_tokens` of the latest
request (what the model was sent; output is not counted). The hook reads
the last 256 KB (4 MB if no reply is there) of the agent's own record
(`agent_transcript_path`, else `<transcript without .jsonl>/subagents/agent-<agent_id>.jsonl`).
The highest figure told is kept in `<temp>/mem-harness/<session>-<agent>.ctx`.

**Spend** (`mh_hooks::spend`, contract C10). A byte cursor per session
and agent (`.spend` beside it) marks how far the record was fed; only
complete lines are read, at most 16 MB. Requests are deduplicated by
`requestId` (the last line wins) and sent as `{agent, task: "session",
model, tokens_in, tokens_out, cache_read, cache_write, context, key, at}`
(`at` cut to seconds). The cursor moves on when Libellus answered, and
stays when it could not run. Nothing is fed without a `.libellus` store.

**Quiet sub-agents** (`mh_hooks::quiet`, `brief.quiet_minutes`, default
30, 0 off). An agent that never stops to wait is invisible to its lead, so
the hooks use each sub-agent tool call as its heartbeat. SubagentStart and
every PostToolUse that carries an `agent_id` write
`<temp>/mem-harness/agents/<session>/<agent>.seen` (`1 TAB <unix seconds>
TAB <type> TAB <name> TAB <agent id>`, in place, no rename); SubagentStop
removes it. An interim stop (0.12.0) writes it again with the stop's time
and writes `<agent>.wait`, the task ids it waits on; the agent's next call
removes `.wait`. A waiting agent past the figure is told only when Vigil
(`vigil list --session <id> --all --json`, asked only then) does not show
one of its tasks still running (ended: `gone`, `finished`, `expired`, or
0.2.0's `..., shell exited <code>`), or when Vigil cannot tell: "paused N
minutes ago, waiting on its own background run (ids), and no tool call
since; Vigil shows none of it still running, so it may never be woken"
(or "cannot be seen here"). An agent that handed back or was stopped is
not on the list (see an agent's state, above). Before, an interim stop removed the record,
so an agent never woken after its work ended was never named. The main
agent's PostToolUse, UserPromptSubmit and Stop run
the check, at most every 3 minutes (`.check` in the same folder holds the
last time; the other calls read only that file, or find no folder): each
record quiet for the figure is told once (`<agent>.told` = `1 <last
seen>`), again at three times the figure (`2 <last seen>`, said plainly:
probably stuck), most quiet first, under one header saying that a single
long tool call looks the same (a 25-minute build, an agent waiting on its
own sub-agent), so the lead checks before acting. A told file whose
last-seen time is not the record's is an older spell: a call ends the
spell and a later one is told anew. At Stop the news keeps the agent going
once, as ended jobs do; with `stop_hook_active` nothing is checked, and a
told agent is never told again in the same spell, so one piece of news
holds one stop. The rules for the cases around it:
- *Two main agents in one project* are two sessions; records are per
  `session_id`, so each main agent hears only of its own sub-agents.
- *A sub-agent's own sub-agents* run in the same session (their hook
  input carries the same `session_id` and their own `agent_id`); they are
  watched like the others and named to the main agent, not to the
  sub-agent that started them: the input does not say who the parent is.
  A parent waiting on its child makes no call either; the header's
  long-call caveat covers it.
- *A sub-agent resumed after it stopped* may get no SubagentStart; its
  next tool call writes the record again, so it is watched from then on.
- *A restart*: SessionStart with `source` `startup` or `resume` removes
  that session's records (the old process's agents are gone); after a
  compact they stay. A new session id has its own folder, so an older
  session's agents are never named. Folders with nothing written for 7
  days are removed at session start, as snapshots are.
- *No call yet*: a sub-agent that hangs before its first tool call is
  timed from its SubagentStart.
- Not seen: while the main agent makes no hook call itself (idle between
  turns) it hears nothing; it is told at its next tool call, prompt or stop.

The hub heartbeat is not sent from the hook: `coordinationhub` costs about
38 ms of process start on every tool call and would register every
sub-agent in the hub; a file stamp costs a write.

**The first-edit hint** (`mh_hooks::first_edit`, `brief.first_edit_hint`).
The routes table is shown at session start, hours before the moment it
helps. After an agent's first call of a `brief.edit_tools` tool in a
session, PostToolUse gives it the `first-edit` template once (which tests
to run, who breaks, would a test notice). The text is
`templates.texts["first-edit"]` from the user's layer, else the built-in
one (a project file cannot set `templates`); lines naming a tool that is
off are left out, and when no line naming a tool is left (none of those
backends configured, or all off) nothing is said. Only the main agent and
sub-agents whose `role_for` kind is `general` (or have no card) get it;
role cards already carry these moments. The stamp
`<temp>/mem-harness/<session>-<agent or main>.edit` is written before the
text is built; a call that is not an edit does no file work, a later edit
one existence check.

**Tools the short list hides** (`Config::unlisted_line`,
`Templates::fill_named`). With `listed_tools` set, an agent cannot call a
tool Claude Code was not shown, so a role card, the first-edit hint and a
`harness_template` text that name such a tool end with one line: "Not in
your tool list, so run them through harness_call {tool, arguments}: a, b."
(the tools the kept lines name, each once; the `harness_*` tools are always
listed). Writing each name as a `harness_call` would cost a few words per
name and read worse; one line names exactly which ones. The server's
instructions put routes to listed tools first and the others after one
line, "Not in your tool list; run these through harness_call:", which is
dropped first when the instructions are too long. Without a short list
nothing changes.

**Role cards.** `Templates::role_for(agent_type)`: `templates.roles`
(any case), then `config::ROLE_WORDS` in the type (review, audit ->
reviewer; skeptic, check, judge -> checker; finish, runner -> finisher;
build, implement, coder -> builder), else `general`. `Templates::fill`
leaves out a line naming a tool whose backend is not configured or whose
own name is disabled, or that is missing from the list the MCP server saved
for that backend (`mh_core::offered`, `<harness>/tools/<backend>.json`,
trusted while it was made under the same disable list), so a tool off
through its group is not named.

**The stop check's "rules" mode.** Edited files are the edit tools'
`file_path` / `notebook_path`, made relative to the project and matched
with `config::path_matches` (`*` matches any run, `/` included; `dir/*`
also matches `dir`). A path outside the project, or one matching
`brief.save_paths`, is never a rules change (before 0.7.1 `*/.claude/*`
matched the whole path of Claude Code's own memory files). Edits made
through a shell are not seen by name. The turn saved when a save tool ran,
an edit matched `brief.save_paths`, or a shell command named
`/.claude/projects/.../memory`; a shell `git commit` (a `commit` word after
a `git` word) counts as recorded. Either one lets the agent stop, in
`"edits"` mode too (up to 0.11.0 a commit counted only in `"rules"` mode, so
an `"edits"` turn that committed its work was still blocked).

"States a decision" is a whole-word, any-case match of one of
`brief.decision_words` in `last_assistant_message` (else the record's
last assistant text), in a sentence that decides: not inside quotes or
back-quotes on its line, not in a sentence ending in `?`, not within six
words after a negation, condition or contrast (`not`, `nothing`, `if`,
`whether`, `opposite`, `...n't`, ...), not within six words of a word that
reports it kept (`already`, `saved`, `recorded`, `committed`, ...; the
whole sentence up to 0.11.0, which lost "I decided to read everything ...,
as the code already does"), and made here (`memory::made_here`, field
report of 2026-12-11, item 7, whose sentences are the test): none of
`you`, `your`, `they`, `their`, `owner`, `user`, `lead`, ... among the three
words before; `decision` after `my` or `our`, at the sentence start, or
followed by `:`; `decided` after `i`, `we`, `i've` or `we've` within three
words with no `had`, `would`, `might`, ... between, or at the sentence
start; `do not use`, `never use`, `always use` at the sentence start or
after `we` or `i`. Other words, a project's own included, get only the
common checks. A message that
quotes one of the words is about the words and never counts. It does not
block (section 13 of the field report: a blocked stop costs a full
request, and it fired on the turns that recorded most carefully; the
PreCompact "Not yet recorded" list already covers loss at a compact). The
main agent's Stop writes `<state>/agents/<session>/.decision-note`, and
the next UserPromptSubmit of that session reads, removes and says it. A
sub-agent gets none: its final message reaches its lead. A
builder (by `role_for`) whose final message has no line starting
`Claims:` or `Untested:` is asked for them, naming only tools that are on.

**Protected files** (`brief.protected`) may come from the project file:
the entries are path patterns (`config::valid_path_pattern`: letters,
digits, `._-/*@+`, relative, no `..`), shown in back-quotes, so a project
cannot put prose into the brief through them.

The brief's sections are `brief_sections` in the config, run concurrently
and kept in order; `parse` picks the reader (`text` puts the command's
stdout under `heading`; the others are the built-in Libellus, Relatum,
Adsertio and Chisel readers). A section's trim marker names its `tool`.
Before the budget is split by weight, every non-empty section gets room
for its first line and its trim marker (when all of them fit), so none
vanishes unannounced. Output of a `text` section and Chisel's issue lines
come from a third party: control characters are dropped and a line that
would start with `#` is shown as `[#] ...`, so it cannot pose as the
brief's own headings. Libellus output is kept as is (its headings are
part of the brief), and the Relatum and Adsertio readers build their own
lines.

The stores the Setup section, `harness_init` and the hooks check are
`stores`. Each tool finds its store its own way, and the harness must
agree with it (`mh_hooks::stores::locate`). `StoreSpec` has no field for
this, so the rule is kept in `stores.rs` by tool name: `libellus` stops
at the first `.libellus` walking up and refuses a symlink or file there;
`adsertio` walks past a symlink or file to the first real folder; any
other tool, Relatum included, follows a symlink to a folder and walks
past a file, with the same lookup (`mh_adapters::relatum::store_dir_in`)
the brief's rules section reads from. A refused store is named with the
reason in the brief, and `harness_init` does not run over it.

The "Not yet recorded" list is found under that label as a heading of any
level, a numbered (`8. Not yet recorded:`) or a bold line, any case; fenced
code is skipped. Inside it, a line that starts with a note kind and a
colon (bulleted, numbered or bare) is always an item, even when it ends in
a colon; other bulleted or numbered lines are `finding` items, and so is
a `context:` line (0.12.0): from Libellus 1.9 a `context` note is the
agent's one current state and writing one retires the older, and an
unsaved line is not a state. A list
under a heading ends at a heading of the same or a higher level or at a
numbered label; one under a numbered label ends at any heading or numbered
label (bold lines inside either are sub-headings); one under a bold label
ends at any label. Each line has control characters and runs of spaces
collapsed. A line of at most 200 characters is the note's summary; a longer
one gets its sentences that fit as the summary (else its words that fit,
with `…`) and the whole line as the note's `body` (Libellus takes `body` in
a batch item), so nothing is lost and no summary ends inside a word. Lines
already saved as a
`from-compact` note of `main` (the next summary repeats the last list),
and repeats within one summary, are skipped: `libellus ls` is read page by
page with its `next_before_id` cursor (2000 notes a page, halved when a
page is too large to read whole), stopping once every line was found, and
at most 40 notes are read with `libellus get` for their tags. If that
check cannot finish, the lines are saved anyway and the report says so.
If Libellus refuses the whole batch (non-zero exit, Libellus 1.7 and
older), each line is retried alone. Libellus 1.8 writes the good items of
a batch, exits 0, and lists the others under `refused` (`index`, `reason`,
`limit` when one was broken): only those are looked at, never one that was
written. One refused for a `limit` its summary passed is sent once more,
alone, with the summary cut to the limit at a word end (the body still
whole); any other is reported with its reason. A batch that timed out or
could not start is not retried. The
whole PostCompact stops after 30 seconds and reports what it did not
save.

The stop check reads the last 8 MB of the transcript and looks at the turn
after the last prompt, or after the last stop-nudge feedback (`Stop hook
feedback: ...`; those edits were already asked about). A prompt is a user
entry someone typed: meta entries, the compact summary, entries whose
`origin.kind` is not `human` (task notifications, peer and coordinator
messages), text that is only `<system-reminder>` blocks, local-command and
shell-escape output, and interrupt markers do not start a turn. When no
turn start is in the part read, the agent may stop. Edit and save tools
are `brief.edit_tools` and `brief.save_tools` (default edit tools `Edit`,
`Write`, `MultiEdit`, `NotebookEdit`); shell tools are `Bash` and
`PowerShell`.

Whether the turn changed files comes from git when it can
(`mh_hooks::snapshot`). A snapshot is the time it was taken, `HEAD`, and
a hash of the entries of `git --no-optional-locks status --porcelain=v1 -z
--untracked-files=normal` with each listed path's size and modification
time. When only `HEAD` moved, the tree counts as changed only if a
non-merge commit made since the baseline is reachable from the new `HEAD`
and not the old one (`git log --no-merges --format=%ct old..new`): a
commit made in the turn counts, a `pull`, `checkout` or `reset` to commits
made earlier does not (a `pull --rebase` that rewrites local commits
does). The baseline
is taken at UserPromptSubmit (main agent) and SubagentStart (that
sub-agent), and saved in `<temp>/mem-harness/<session_id>[-<agent_id>].snap`
(ids cleaned to `[A-Za-z0-9_-]`; written to a fresh file and renamed, so a
planted symlink is replaced, not followed; files older than 7 days are
removed). At Stop and SubagentStop a new snapshot is taken: the turn
edited files when it differs from the baseline and the turn ran an edit or
shell tool (edits the user makes in an editor while the agent only reads
are not the turn's). The new snapshot then becomes the baseline, whether
the agent was nudged or allowed to stop, so one set of changes is asked
about once. Outside git, without a baseline, or when git fails, the edit
tools in the transcript decide. Git calls share the brief's command
timeout. A project with none of the stores is never nudged and runs no
git. SessionEnd is not used: it cannot reach the model and has 1.5
seconds.

Hook commands run with the brief's timeout over the whole run, output
included; on Unix each runs in its own process group. On timeout (or when
something it started still holds its output at the deadline) the group
and every descendant listed by `ps` before the kill get TERM, then KILL
after 200 ms, through `mh-sys` (no `kill` binary). On Linux the hook
process makes itself a subreaper (`mh_hooks::adopt_orphans`, called by
`run_hook` only, as orphans stay zombies until the process exits), so a
process that double-forked out of a command's tree is re-parented to it
and stopped with the timed-out command.

On Windows, where there are no process groups or signals, each command is
put in a job object as soon as it starts; every process it starts later
joins the job, and the job is ended where Unix kills the group. The hook
process and the MCP server clear the inherit flag on their own stdin,
stdout and stderr at startup (`mh_sys::stop_std_inheritance`): std starts
children with handle inheritance on, so otherwise every child, and anything
it leaves running, would hold a copy of Claude Code's pipes, and Claude
Code would wait for the last of them to exit before seeing the end of a
hook's output.

## Ownership and integrity (Sigillum wiring, 0.8.0)

The cross-repository contract is Sigillum's `docs/WIRING.md`; this is the
harness's part. Each tool works alone; the wiring lives only in the
harness, and only when the config has a backend named `hub`
(CoordinationHub 1.5.0 or later). The hub is asked through its CLI (the
program of the hub's `ready` command), with the store the server gets
(`--storage-dir <data>/<project id>/hub`, `mh_hooks::hub::store_flag`) and
`--project-root`, so the hook and the server read one store. The gate is
the exception: it asks about the file's own project (below).

**Identity.** One name per agent, as everywhere: `main` (`main_agent`) for
the main session, `identity::subagent_name(agent_type, agent_id)` for a
sub-agent (from the hook input's `agent_id` and `agent_type`). The gate asks
about that name. The proxy cannot tell which agent made an MCP call, so the
feed takes the call's own `agent`, `agent_id` or `author` argument when it
is a valid agent name (`identity::valid_agent`), else `main_agent`.

**Root registration.** SessionStart runs `coordinationhub register main
--json` (no `--parent-id`) on a thread beside the brief's sections (7 ms).
A root agent is one the hub registered with no parent, and only a root
agent may call `plan_set` and `plan_supersede`. A second start finds `main`
active under another process and gets `collision`, which leaves the first
registration in place: done. Any other refusal or failure is one line under
`## Setup`; a hub CLI that is not found says nothing more (readiness already
names it).

**The write gate** (`mh_hooks::hub::gate`, `mem-harness hook pre-tool`).
For `Write`, `Edit`, `MultiEdit` and `NotebookEdit` it takes
`tool_input.file_path` or `notebook_path` and runs `coordinationhub gate
--agent-id <agent> --json --project-root <root> --storage-dir <dir> --
<path>`: one process start per edit (the hook skips the project's
bookkeeping and only sets the commands' environment), at most 5 s
(`command_timeout_s` if lower). Exit 1 with `{"allow": false, "reason"}`
becomes
`{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":<reason>}}`.
Exit 0 prints `{}`; the gate never answers `allow`, which would skip
Claude Code's own permission check. A hub that cannot answer (not found, a
1.4 hub's `invalid choice: 'gate'`, exit 2 for a store it cannot read, a
timeout, output that is not its answer) must never block the user's edits:
the write is allowed and the session hears why once, as `systemMessage`
(and a stderr line), marked by `.hub-gate-warned` in the session's state
folder. Any other tool prints `{}` before any work.

*Whose hub the gate asks* (0.9.0; before, always the session's, so a
session started in repo A could write into repo B's superseded area).
`mh_core::project::file_root` resolves the project from the file:
1. a relative `file_path` is taken against the hook input's `cwd` (the
   session's root when that is empty);
2. its nearest existing ancestor folder is canonicalised and the rest of
   the path put back on (the file need not exist), and that full path is
   what the hub is sent after `--`;
3. if `MEM_HARNESS_PROJECT` is set and that folder is inside the session's
   root (which the variable named), the session's root: the variable
   decides the project for files in it, never for files outside it;
4. else the nearest folder at or above it holding `.git` (a folder, or the
   file of a linked worktree or submodule, so a worktree is its own
   project, as its own sessions are);
5. else, a file in no repository, the session's root.
`--project-root`, the store flag (`<data>/<that project's id>/hub`) and the
command's working folder are that project's. The hub's `gate` only reads,
so a project with no hub store is allowed without one being made. The
config stays the session's.

The hub denies a path
under a superseded plan area (`plan_supersede`) and a file another agent
has locked; `main` is gated like everyone else (it lifts an area with
`plan_supersede lift: true`).

**The registry feed** (`mh_proxy::seals`). After a successful
(`isError` not true) `libellus_note`, `libellus_resolve`,
`libellus_promote`, `relatum_new`, `relatum_edit`, `relatum_supersede` or
`relatum_append`, the proxy walks the reply's payload (as for jobs:
`structuredContent`, else the first JSON text item) and collects every
object with a string `ref` and a string `stamp`, at any depth, in order, a
ref once. It sends them in one `seal_put {agent_id, items:[...]}` to the
hub backend, on a thread of its own after the reply is made: the reply is
never changed, delayed or failed. Each item carries the state the note
has (0.12.0, field report 2026-12-11 F2; before, every item was `{ref,
stamp}`, so the hub held answered questions, findings and retired states
as open): `status: open`, or no status (Relatum), is `open`; another
status is `done` with `delivers: ["<ref>@<stamp>"]`; `superseded: true`
is `superseded` with `replaced_by`, the note its body's `SUPERSEDED: by
<id>` names (else done). `seals::plan` also reads Libellus's `retired`
ids and the `ids` of a resolve by `lane` or `keep`, and a batch's items
(no status), each with the backend's own `get` before sealing, and seals
Relatum's `supersede` (`old`, `new`; its server's `structuredContent`
wraps the reply in `result`) as the old note `superseded` by the new.
Feeds take a ticket when their write returns and reach the hub in that
order (`FeedTurn`), so a note's open seal never lands after its resolve.
`hub::done_seal` (the builder's hand-back) ignores `libellus:` seals: a
closed note is not a delivery. Adsertio's verdicts are not fed (they are
computed at each view) and board tasks (`libellus_plan`, `closed`) never
had seals. Nothing is fed when the hub's
`seals` group or `seal_put` is switched off. A hub that listed its tools
without `seal_put` is not called, and the failure names why: a hub older
than 1.5.0, the project's `AGENTS.md` `agent-tools` allow-list
(`coordinationhub: tools ...`) leaving the seals group out, or the hub's
variables in the harness's config. When the project's allow-list leaves
the seals group out and the feed is on, the harness starts the hub with
`COORDINATIONHUB_TOOLS` set to that list plus `seal_put`
(`Config::seal_put_env`; the variable wins over the file per key, so the
rest of the project's list stands). Every refusal (another
agent's seal, a bad stamp), call failure or old hub is counted in
`harness_status` under `seal_feed` (`fed`, `sealed`, `failed`,
`last_error`), kept in the standing faults (`_harness/faults.json`, the
main agent's brief says it) and logged once per distinct text on the
server's stderr.

**The plan in the brief.** The built-in `brief_sections` entry `hub_plan`
(`parse: hub-plan`, `coordinationhub plan --json` plus the store flag,
`only_if_store: hub`) gives `## Plan (CoordinationHub)`: objective, next
step, each superseded area with its paths, what replaced it and why, and
the plan stamp; nothing when the plan has no objective, next step or
superseded area, or the hub is older than `plan`. Its text goes through
`brief::neutralise`. A sub-agent's brief (any agent but `main_agent`) adds
the pre-flight line: restate the objective and the areas not to touch, and
stop and re-read when `hub_plan_get`'s `plan_stamp` differs from the one in
the brief. A user config written before 0.8.0 lacks the entry; add it from
`print-config`.

**Done seals at a builder's hand-back** (0.9.0, CoordinationHub 1.6.0's
read-only `coordinationhub seals`). SubagentStop's ask for `Claims:` and
`Untested:` lines (`memory::stop_with`) is skipped when `coordinationhub
seals --json --owner <name> --state done --limit 20 --project-root <root>
--storage-dir <dir>` lists a seal owned by that sub-agent (its harness
name) in state `done` whose `updated_at` (unix seconds, a number) is at or
after the sub-agent's start. The start is written by SubagentStart as
`<state>/agents/<session>/<id>.start` for a builder (role card `builder`)
when `ask_handback` is on and a hub is configured, kept at its first value,
read at SubagentStop and removed with the other records; without it any
done seal of the agent counts. A hub that is missing, older (`invalid
choice: 'seals'`), broken, or answers with something else counts as no
seal, so the ask is made as before, silently. The ask itself adds "Or, if
your delivery is stamped: hub_seal_put (agent_id=...) with state done and
delivers [...]" when `hub_seal_put` is on.

**Open work in the brief** (0.9.0). The built-in section `hub_open_work`
(`parse: hub-open-work`, `coordinationhub seals --json --state open
--limit 6` plus the store flag, `only_if_store: hub`, tool `hub_seal_ls`,
weight 5; `--limit 12` since 0.12.0) gives `## Open work (CoordinationHub)` and one line, "- Open
work: N open (ref (owner), ...)" with each ref in back-quotes, naming the
first five (the reply is
newest first); `...` only when more than five are open, and when the hub
says `more` (older seals than the 12 asked for) the line ends "; older
ones not checked: hub_seal_ls state=open" once, with no `+` and no count
implied. Nothing when none
is open or the hub is older than `seals`; a failure is one line. Refs and
owners go through `brief::neutralise`. Since 0.12.0 a seal is shown only
when its note is still open where it lives (`brief::still_open`): a
`libellus:<agent>/<id>` seal is asked with `libellus get` (all of them at
once, about 20 ms each on Windows), a `relatum:<id>` seal is read from the
store (superseded is closed); other refs, and notes that cannot be read,
are shown as the hub has them. The count is of the seals checked and still
open; when every listed seal is closed and the hub has more, the line says
so and names `hub_seal_ls state=open` the same way. This
covers hubs written before 0.12.0 and notes closed outside the harness. A user config written before 0.9.0
lacks the entry; add it from `print-config`.

`harness_brief` still runs the sections as commands; the hooks never hold
an MCP connection, which is why both features need the CLI.

## Sigillum as a backend (0.9.0)

`sigillum` is a stdio backend (`sigillum-mcp`, Sigillum 0.3.0 or later;
`ready: sigillum ready --json`). It is stateless: no `storage`, nothing in
`git_exclude`, no store in `stores`. It has no switch variable
(`disable_env` empty, as for Adsertio: a `disable` trim of it is refused
at load, and `hide_tools` still hides tools in the proxy) and `strip_prefix: "sigillum_"`, so its tools are exposed as
`sigillum_hash`, `sigillum_verify`, and so on, not `sigillum_sigillum_*`.
It owns no feature in the ownership table: nothing else offers stamps, so
there is no duplicate to hide. The route "is this file or delivery
unchanged since it was stamped" names `sigillum_verify`, then
`sigillum_verify_manifest` and `sigillum_hash`. A missing binary is a
backend that is not ready, like any other; Sigillum 0.2 (no `ready`) is
"too old to report readiness".

## Vigil as a backend (0.10.0)

`vigil` is a stdio backend (`vigil-mcp`, Vigil 0.1.0 or later;
`ready: vigil ready --json`, whose line has the C1 shape). Its state folder
(`$VIGIL_STATE_DIR`, `$XDG_STATE_HOME/vigil`, `~/.local/state/vigil`; on
Windows `%LOCALAPPDATA%\vigil`) is
outside every repository and machine-wide, because it watches process
groups of every session, so it has no `storage` and nothing in
`git_exclude`. `disable_env` is empty and `strip_prefix` is `vigil_`, so its
tools are exposed as `vigil_stale`, not `vigil_vigil_stale`. `vigil_list`,
`vigil_stale` and `vigil_show` are marked read-only (C4). It owns no feature:
the quiet-agent heartbeat (`mh_hooks::quiet`) names an agent that made no
tool call; Vigil names the process or wait it is stuck on, and the two are
not duplicates. The route "is a background process or wait stuck"
names `vigil_stale`, then `vigil_list`, `vigil_show` and
`vigil_kill`.

Under Claude Code, Vigil's hooks (`vigil hook <event>`) are installed beside the
harness's in `settings.json`, not run by the harness: they register what agents
start, and a harness hook that started Vigil would add a process start to every
tool call for every user, Vigil or not. Under AGY (`mh-hooks/src/agy.rs`),
Mem-Harness forwards `session-start`, `stop`, `subagent-start`, and
`subagent-stop` to `vigil hook --host agy <event>` when `vigil` is installed.
Each Vigil hook does local file work only and never starts CoordinationHub.
`vigil watch` is not a tool: it runs as a background task, so the agent starts
it from the shell.

## Mnema, Atlas, and Praxis as backends (+ Velum shared core)

- **`mnema` (#12):** stdio backend (`mnema-mcp`, `ready: mnema ready --json`,
  `strip_prefix: "mnema_"`). Stores cross-project bitemporal semantic memory,
  rooms, docs, and personal skills globally at `~/.mnema` (`MNEMA_HOME`),
  outside any repository, so it sets no per-project `storage`. Owns
  `cross-project-semantic-memory` (`protect: ["recall", "remember"]`).
- **`atlas` (#13):** stdio backend (`atlas-mcp`, `ready: atlas ready --json`,
  `strip_prefix: "atlas_"`, `env: { "ATLAS_MEM_HARNESS_MODE": "1" }`). Keeps
  its rebuildable macro architecture graph outside the repo via `storage:
  { kind: "cache", env: "ATLAS_DIR" }` and adds `".atlas"` to `git_exclude`.
  Owns `macro-architecture-graph` (`protect: ["query_subgraph",
  "diff_impact", "cross_impact"]`).
- **`praxis` (#14):** stdio backend (`praxis-mcp`, `ready: praxis ready --json`,
  `strip_prefix: "praxis_"`, `disable_env: "PRAXIS_DISABLE"`). Embeds the
  verbatim `Velum` pure-`std` core and keeps its durable WAL and oracle store
  outside the repo via `storage: { kind: "data", env: "PRAXIS_DIR" }` with
  `".praxis"` in `git_exclude`. Owns `rsi-lesson-lifecycle` (`protect:
  ["select", "ingest", "test_plan"]`). `mh_hooks::ready::STATES` includes
  `"constitution_tampered"` so Praxis tamper reports are surfaced honestly.
- **Praxis hook lifecycle (`mh_hooks::praxis`):** controlled by
  `brief.praxis_mode` (`"off" | "shadow" | "canary" | "autonomous"`, default
  `"shadow"`, validated fail-closed across user and project overlays).
  `SessionStart` and `SubagentStart` invoke `praxis select --budget-bytes 2400
  --json` with `Config::launch` env (`PRAXIS_DIR`, sibling stores,
  `MEM_HARNESS=1`), persist `(episode_token, injected_lessons)` keyed by
  `(session, agent_id)`, and append a compact fenced section strictly inside
  `BRIEF_ROOM` (9,500 chars). `Stop` and `SubagentStop` load and clear the
  binding and invoke `praxis ingest --from-siblings` (or
  `--terminated-abnormally` on failure/timeout/`DISPOSED`, with `--shadow` in
  shadow mode; followed by `praxis distill --json` and `praxis evaluate
  --json` in `canary`/`autonomous`). Missing `praxis` binaries degrade
  silently without hook errors or Stop blocking.

## Claims about rules

Decided 2026-11-26: the Relatum evidence adapter lives in **Adsertio itself**
(1.5.0, pointer `relatum:.swarmnotes#<note-id>`), so every view computes the same
verdict. The harness has no verdict tool of its own; `mh-adapters::relatum`
only reads notes to list active rules in the brief. Verdicts on `relatum:`
pointers come only from Adsertio (`adsertio_view`).

## Known limits

- On Unix each backend server runs in its own process group, and when its
  connection ends (exit, crash, write error, over-long line, shutdown) the
  group gets TERM, then KILL after 500 ms. A process that left the group
  (`setsid`, a daemonizing double fork) is not reached. On Windows each
  server is put in a job object right after it starts, and the job is
  ended at once (Windows has no TERM); dropping the connection closes the
  job, which ends whatever is still in it. A process the server starts in
  the moment before it joins the job is not reached (std does not expose
  the thread handle a suspended start needs). With `keep_children`, a
  process the server started that keeps the server's pipes open
  keeps that connection's threads alive until it exits: the reader and
  stderr threads wait for EOF, and the writer can stay blocked in `write`
  if that process holds stdin without reading it. Nothing waits on those
  threads (calls time out, the exit is noticed without stdout EOF, and the
  last replies are waited for 1 s at most), so it costs idle threads per
  restart, not a hang. std cannot close a pipe under a blocked thread.
- A backend's event sink runs on its stdout reader thread, so a slow sink
  (the proxy relaying progress to a client that reads slowly) delays the
  replies behind it; after the server exits, a reply still being read is
  waited for until the waiting calls' deadlines.
- `call_s` counts from when the call is sent. A call that has to start the
  server first waits for the start too (bounded by `handshake_s`); its
  cancel token is honoured during that wait, and the start goes on.
- Hook timeouts reach the command's process group and its descendants
  listed just before the kill. On macOS (no subreaper) a process that
  double-forks and whose middle process exits before that listing is
  re-parented to launchd and not reached; its output is no longer waited
  on. On Linux such orphans are found, but with several hook commands
  running at once an orphan cannot be told apart by command, so a timeout
  stops every orphan the hook process adopted.
- Stores are found by the project's path. Renaming or moving a project
  starts it with empty stores until `mem-harness projects move` carries
  them over; `doctor` and `projects` show the orphaned ones. A tool run by
  hand without `mem-harness env` looks in the project and finds none.
- Worktrees of one repository have separate stores (chisel's reuse of the
  main checkout's snapshot only works when its stores are in the project).
- The stop check's git snapshot does not see ignored files, files outside
  the repository, or an edit inside an untracked folder that git lists
  only as `dir/` (only the folder's own time is read). Edits the user makes
  while the turn runs a shell or edit tool count as the turn's, and so do a
  concurrent sub-agent's. Outside git, edits made with shell commands are
  not seen.

## Per-diff reviewer gate, brief fencing, protection guards, and measurement

- **Per-diff reviewer gate (`mh-hooks/src/verdict/`, `crates/mem-harness/src/gate_cmd.rs`):**
  Verdicts live in `<harness>/gate/` keyed by `(worktree, base, head)`.
  `verdict::record_answer` reads `chisel_diff_impact` answers (supporting both
  Chisel 0.29's `suppressions` / `allows_with_reason` / `checkout` / `head` /
  `base_ref` and Chisel 0.28's older shape without going red on Rust iterator
  `.skip(`), ignores answers from maps behind `HEAD` (`behind_commits > 0` or
  `map_age`), and confirms every reported line against `git diff base head`.
  A red verdict blocks only a reviewer started on that diff and is cleared
  when `HEAD` moves or a person runs `mem-harness gate waive` from an
  interactive terminal (TTY check + refuses agent session env vars; `PreToolUse`
  denies shell `gate waive` and edits to `_harness/gate/`).
- **Brief `<stored-data>` fencing (`crates/mh-core/src/velum/`, `mh-hooks/src/brief.rs`):**
  Embeds the Velum `fence` subset (`crypto.rs`, `fence.rs`, `unicode.rs`,
  `unicode_nfkc.rs`, `unicode_tables.rs`, verified by `velum embed-check`) and
  wraps stored sections (Libellus notes, Relatum rules, Adsertio claims,
  CoordinationHub plan and open work) in `<stored-data>...</stored-data>`,
  keeping headings outside the tags and escaping embedded closing tags.
- **Protection guards (`crates/mh-sys/src/file_id.rs`, `mh-hooks/src/protect/`, `hub.rs`):**
  `file_root_with` canonicalizes existing files (resolving Windows 8.3 short
  names and symlinks); `protect/` matches hard links by OS file identity
  (`GetFileInformationByHandle` / `dev`+`ino`), loads repo-root
  `.mem-harness/harness.json` when the session started in a parent folder, and
  unconditionally denies file-tool or shell writes under `<os-home>/.config/sigillum/`
  (resolving `<os-home>` from the OS user profile rather than `HOME`/`USERPROFILE`).
- **Sub-agent measurement (`mh-hooks/src/measure/`, `crates/mem-harness/src/measure_cmd.rs`):**
  Appends per-subagent run records to `<harness>/runs.jsonl` at `SubagentStop`
  and `SubagentHandback` (deduplicated by `(session_id, agent_id)` on read)
  and summarizes median tokens and turns by agent kind with vs without each
  backend. `harness_measure` refuses sub-agents and is omitted from sub-agent
  allow-lists.


