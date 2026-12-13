# Mem-Harness

One MCP server and one set of Claude Code hooks in front of eleven std-only
Rust tools: Probatio, CoordinationHub, Wikifier, Stele-context, Adsertio,
Libellus, Chisel, Trammel, Relatum, Sigillum and Vigil. Each shared feature has one owner, so there are
no duplicate tools. Rules, claims, notes and the task board come back as one
brief at session start, after compaction, and for every sub-agent.
Claude Code still runs the loop, the tools and compaction; the harness sits
in front of the tools.

Zero dependencies (std only). MIT licensed. Design and contracts: [DESIGN.md](DESIGN.md).
Measured against nine of the tools wired up separately (before Sigillum): [bench/](bench/).

## Install

The eleven tools must be on `PATH` or in `~/.cargo/bin` (a missing one shows as
not ready, and the rest work). Adsertio must be 1.5.0 or later (Relatum
evidence).

From npm (Linux x64 and arm64, macOS x64 and arm64, Windows x64; Node 18 or
later only runs the launcher, the harness itself is the native binary):

```sh
npm install -g @iron_adamant/mem-harness
mem-harness doctor                                 # every backend binary and CLI found?
```

Use `npm install -g` rather than `npx` when you wire the hooks (below):
`mem-harness install` prints the path of the native binary it runs as, and
under a global install that path
(`<npm prefix>/.../node_modules/@iron_adamant/mem-harness-<os>-<cpu>/mem-harness`)
has no version in it, so `npm install -g @iron_adamant/mem-harness@latest`
upgrades in place and the hooks keep working. Hooks run that binary
directly, never Node. Run from an `npx` (or `pnpm dlx`, `bunx`) cache,
`install` warns: that path goes when the cache is cleared or the version
changes. Two more cases change the path, and need `mem-harness install` run
again and its paths replaced: switching Node versions under a version
manager such as nvm (each Node version has its own global prefix), and an
install inside one project's `node_modules`. On Windows, quit Claude Code
before upgrading: a running `mem-harness.exe` cannot be replaced.

Prebuilt archives for the same five platforms are on the
[releases page](https://github.com/IronAdamant/Mem-Harness/releases)
(with `SHA256SUMS`), or build from source:

```sh
git clone https://github.com/IronAdamant/Mem-Harness && cd Mem-Harness
cargo install --path crates/mem-harness --locked   # -> ~/.cargo/bin/mem-harness
mem-harness doctor                                 # every backend binary and CLI found?
```

The MCP server is `mem-harness mcp` on stdio. `mem-harness install` below
prints the exact entry; by hand, for a client other than Claude Code:

```json
{ "mcpServers": { "mem-harness": { "command": "mem-harness", "args": ["mcp"] } } }
```

It is also listed in the MCP Registry as `io.github.IronAdamant/mem-harness`
(npm package `@iron_adamant/mem-harness`, argument `mcp`). The hooks are
Claude Code settings, so the registry entry alone gives the tools without
the briefs; wire the hooks as below.

## Wire it into Claude Code (once, for every project)

```sh
mem-harness install
```

prints the commands and settings, with the real path to the binary filled in.
In order, they:

0. back up `~/.claude.json` and `~/.claude/settings.json` as
   `*.bak-mem-harness-<date>` (Roll back below restores these);
1. add the server for every project with
   `claude mcp add --scope user mem-harness -- <path> mcp`, and remove the
   per-tool servers it replaces;
2. give the `hooks` block to merge into `~/.claude/settings.json`, in place
   of the Libellus and Adsertio hooks. It wires SessionStart,
   UserPromptSubmit, PreToolUse (matcher `Write|Edit|MultiEdit|NotebookEdit`),
   PostToolUse, SubagentStart, PreCompact, PostCompact, Stop and
   SubagentStop to `mem-harness hook <event>`. If you installed an earlier
   version, run it again and add the entries you lack (0.6.0 adds
   `PostToolUse`, 0.8.0 `PreToolUse`).

Restart Claude Code, and `/mcp` should show `mem-harness` connected. Old
servers or hooks left in place show every tool and the brief twice.

## Wire it into Antigravity (AGY)

```sh
mem-harness install --host agy
```

writes a ready-to-install AGY plugin (`plugin.json`, `hooks.json` wiring full 9-event lifecycle parity — `SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `Stop` — straight to native `mem-harness hook --host agy <event>`, and `rules/AGENTS.md`) and prints the `agy mcp add`, `agy plugin validate` and `agy plugin install` commands. AGY and Claude Code share the same project stores and memory files. Keep hook/rule definitions in the installed global plugin rather than workspace-local shadow copies (`mem-harness doctor` flags shadow copies).

## What survives a compact

The brief comes back after every compact, and holds what was **saved**:
Relatum rules, Libellus notes and board, Adsertio claims, open Chisel issues.
Two hooks cover what was not saved:

- **Before a compact**, the summary is asked to end with a
  `## Not yet recorded` list. After the compact those lines are saved as
  Libellus notes tagged `from-compact`, so they also reach later sessions.
  A line saved by an earlier compact is not saved again, and one line
  Libellus refuses does not lose the others (with Libellus 1.8, which
  writes the good lines of a batch, only the refused ones are looked at;
  none is written twice). A line longer than a note's 200-character
  summary keeps its sentences that fit as the summary and the whole line
  as the note's body. A line with no kind, or of kind `context`, is saved
  as a `finding`: from Libellus 1.9 a `context` note is the agent's one
  current state, and writing one retires the older.
- **When a turn changes configuration, rules or agent definitions and
  saves nothing**, the agent is asked once to save its decisions, rules or
  results before it stops. Plain code edits stay quiet (`brief.nudge_paths`
  says what counts; `"nudge_when": "edits"` asks after any edit, as 0.5
  did). A save is a save tool, an edit to a file in `brief.save_paths`
  (Claude Code's memory folder, `HANDOFF.md`, `DESIGN.md`, `ROADMAP.md`,
  `docs/design/`, ...), or a shell command that names the memory folder; a
  `git commit` in the turn counts as recorded (under `"edits"` too).
  Files outside the project are never rules changes.
- **When the main agent's last message states a decision and the turn saved
  and committed nothing**, it is not stopped: its next prompt carries a
  one-line note saying where each kind of thing belongs, which costs no
  request. A word never blocks a stop. Only a decision the agent makes in
  that message counts ("My decision: ...", "I decided to ...", "We chose
  ...", "Do not use X"): not one that is yours or another's ("as you
  decided", "your decision", "you ruled out"), a past one ("what I had
  decided", "the meshing decision"), a phrase ("the scripts do not use"),
  or a sentence that denies, asks about, quotes or reports a kept
  decision; nor a message that quotes one of `brief.decision_words`. In a git
  repository, edits made with shell commands count too: the hook compares
  the working tree (as `git status` sees it) with where it stood when the
  turn began, and counts the change only when the turn ran an edit or shell
  tool, so your own edits in an editor are not blamed on the agent. Each
  set of changes is asked about once. Outside git, only the editing tools
  count. This costs one extra round trip on such turns. Turn it off with `"nudge_on_stop": false` under
  `brief` in `harness.json`; `"save_unrecorded_on_compact": false` turns off
  the other.

Hooks run as programs, not as the model, so nothing is saved that the model
neither wrote down nor put in the summary.

## What the harness tells agents by itself

- **At session start**: which backends can answer now (`ready: stele, hub`,
  then one line per backend that is not ready, with the call that fixes
  it), the jobs that ended since (failed first), and last session's calls
  per backend, unused ones first. Working files go in `.swarmwork/`, never
  in `.swarmnotes/`; files in `brief.protected` are never to be edited.
- **When a long job ends** (an index, an analysis, a mutation run that
  answered early): the main agent hears it at its next tool call, prompt
  or stop, once.
- **No agent is shown its own token count, limit or share** (models shown
  how close they are to a cap make mistakes over it). The figures are kept
  from outside: when a sub-agent's context passes
  `templates.handback_tokens` (350,000) it is told, without numbers, to
  hand back now, and its lead hears that it reached its hand-back line;
  at `templates.plan_tokens` (300,000) only the lead hears that it passed
  its plan line. The main session is told at the hand-back figure to save
  and tell you, again without numbers.
- **Every sub-agent's hand-back is saved to disk**, in the project's
  `.swarmwork/handbacks/<time>-<description>.md` (the task description its
  lead gave it as a slug, `20261210T191500Z-skin-widths-build-item-2.md`;
  the agent's name when there is none): its `SubagentHandback` report,
  else its final message, else the last text of its record. The file is
  the report alone, ready to file in a lane's folder; `index.tsv` beside
  it has one line per file (file, time, agent, type, agent id,
  description, where the text came from). The lead's next tool call or
  prompt says one line per hand-back: who, its type and description,
  where the file is, and, with an Adsertio store, how many claims that
  agent wrote and how many carry evidence. Role cards say the final
  message is saved there.
- **A stop to wait is not a hand-back.** A sub-agent that starts a build in
  the background and ends its turn to wait for its notification has not
  reported: that stop saves no file, tells the lead nothing and asks the
  agent nothing; the stop after its work reports saves the one file. Which
  tasks are its own comes from its session record (a tool result opening
  with "Command running in background with ID: ...", "... moved to the
  background (ID: ...)" or "Monitor started (task ..."); whether one still
  runs, from the stop's `background_tasks` list when Claude Code sends it,
  else from the record (no notification with a status, no `TaskStop`, a
  Monitor not past its expiry) and, when Vigil is configured, `vigil list`.
  A `SubagentHandback` call always ends the run.
  Settings under `brief`: `save_handbacks` (on), `handbacks_keep` (200
  files) and `handbacks_days` (30).
- **When a record file is ahead of Libellus**: the main agent's brief
  says so in one line when `HANDOFF.md`, `ROADMAP.md` or `DESIGN.md` (the
  `brief.save_paths` entries that name one file) changed more than a day
  after Libellus's newest state note for it, naming both, so the state is
  brought up to date before it is trusted. A state note a later note
  retired (Libellus 1.9, `superseded: true`) is no current state: no line.
  When the brief is trimmed, Libellus's lines keep their state line under
  its heading, or show neither.
- **At a sub-agent's start**: its role card (builder, reviewer, finisher,
  checker, or a short general one), picked by `templates.roles`
  (`{"lane-reviewer": "reviewer"}`) or words in the agent type. Without a
  readiness check from a session start in the last 6 hours, its brief says
  a missing store is made by the first note, rule or claim (and to call
  `harness_init` only if that call fails). The builder, reviewer and
  finisher cards and the review template say the same about long runs, as
  Vigil 0.2.0 does: start the run in the background, start at most one
  wait, then end your turn, you will be told when it ends; never a loop of
  short waits.
- **Whole lines, under Claude Code's limit.** A line of the brief is
  shown whole, or cut at a sentence end with the call that gives the rest,
  or left out naming that call; never cut inside a word. Claude Code shows
  a hook's text of more than 10,000 characters only as a file path and a
  preview, so the start hooks keep the brief under that (9,500 characters,
  whatever `brief.budget_chars` says) by showing fewer whole lines, and
  every hook reply is checked once more before it is written.
- **When a sub-agent goes quiet**: a sub-agent that has made no tool call
  for 30 minutes (`brief.quiet_minutes`) is named to the main agent at its
  next tool call, prompt or stop, once, most quiet first, and once more at
  three times the figure. One long tool call looks the same (a 25-minute
  build), so the line says to check before acting. A sub-agent that ended
  its turn to wait on its own background work is counted from that stop:
  while Vigil shows that work running it is not named; once the work has
  ended (or with no Vigil to ask) and it has made no call since, it is
  named as one that may never be woken.
- **After the first edit**: the main agent and sub-agents with the general
  card are told once which tests to run (`chisel_diff_impact`), who breaks
  (`wikifier_get_dependents`, `stele_impact_radius`) and whether a test
  would notice a wrong line (`probatio_mutate_diff` with `estimate: true`),
  naming only tools that are on (a tool switched off through its group
  too: the MCP server saves what each backend listed). Agents with a role
  card already have it.
- **At a builder's hand-back**: if it has neither a `Claims:` nor an
  `Untested:` line, it is asked once for them, unless the hub has a `done`
  seal owned by that sub-agent, made since it started (CoordinationHub
  1.6.0: `coordinationhub seals --owner <name> --state done`). The ask
  names that option too.
- **The plan** (CoordinationHub 1.5.0 or later): a `## Plan
  (CoordinationHub)` section with the objective, the next step, each
  superseded area (paths, what replaced it, why) and the plan stamp, when
  the plan has any of the first three. A sub-agent is also told to restate
  the objective and the areas it must not touch before acting, and to stop
  and re-read when `hub_plan_get` shows another plan stamp.
- **Open work** (CoordinationHub 1.6.0 or later): a line such as "Open
  work: 6 open (note:main/cache (main), ...)" under `## Open work
  (CoordinationHub)`, naming up to five open seals, newest first, with
  their owners; the `...` stands only when more than five are open, and
  when the hub holds older seals than the 12 it was asked for the line
  ends "older ones not checked: hub_seal_ls state=open" instead of
  implying a count; nothing when none is open. Each listed seal of a Libellus
  note is checked with `libellus get` (all at once, about 20 ms each) and
  each Relatum note is read from its store: a note that is answered,
  retired or superseded is left out, so a hub written before 0.12.0, or a
  note closed outside the harness, never shows finished work as open.
- **In a linked git worktree**: the first time the harness writes its
  tool-store ignores to the repository's shared `info/exclude`, the next
  session start says so once under `## Setup`.
- **Spend**: each agent's token use is fed to the Libellus ledger
  (`libellus spend --stdin`) at every stop, where the project has a
  Libellus store.

## Plan state, ownership and stamps (CoordinationHub, Libellus, Relatum)

With a `hub` backend configured (the built-in config has one) and
CoordinationHub 1.5.0 or later, the harness wires the tools together; each
still works alone, and nothing here runs outside the harness.

- **`main` is the root agent.** Each session start registers `main` with
  the hub without a parent, so the main session may set the plan
  (`hub_plan_set`, `hub_plan_supersede`). Sub-agents are not registered.
- **Paused work stays paused.** Before every `Write`, `Edit`, `MultiEdit`
  and `NotebookEdit` the PreToolUse hook asks `coordinationhub gate` about
  the file, for the agent making the edit (`main`, or the sub-agent's
  harness name). The hub asked is the file's own repository's (its root
  and store), so a session started in one repository cannot write into
  another's superseded area; a file in no repository is checked against
  the session's project. A file under a superseded area, or locked by another
  agent, is refused with the hub's reason ("paused: do not resume; replaced
  by ..."). A hub that is missing, too old or broken never blocks an edit:
  the edit goes ahead and the session is told once why it was not checked.
  The check costs about 20 ms per edit (0.9.1 with CoordinationHub 1.6.1,
  macOS, release build: median 18 ms over 50 edits, the whole hook process
  including the hub's start); other tools never reach it.
- **Every note write is sealed.** After a successful `libellus_note`,
  `libellus_resolve`, `libellus_promote`, `relatum_new`, `relatum_edit`,
  `relatum_supersede` or `relatum_append`, the harness records each `ref`
  and `stamp` the tool returned in the hub (`seal_put`), owned by the
  agent named in the call (`agent` or `author`), else `main`, in the state
  the note now has: an open question stays `open`; a finding, a decision,
  a state or an answered question is `done` (delivering the note at its
  stamp); a state retired by a newer one (Libellus 1.9's `retired`) or a
  Relatum note replaced by `relatum_supersede` is `superseded`, naming
  what replaced it. Notes the reply names without their state (a batch's
  items, `retired` ids, the `ids` of a resolve by `lane` or `keep`) are
  read with `libellus_get` first. Seals reach the hub in the order of the
  writes. Before 0.12.0 every seal was `open`, so the brief listed
  finished notes as open work. The tool's
  reply is never changed; a seal the hub refuses is counted under
  `seal_feed` in `harness_status` (`fed`, `sealed`, `failed`,
  `last_error`). Needs Libellus 1.6.0 and Relatum 1.6.0, whose replies
  carry stamps.

If your own `~/.mem-harness/harness.json` predates 0.8.0, add the
`hub_plan` entry from `mem-harness print-config` to its `brief_sections`;
if it predates 0.9.0, also the `hub_open_work` entry there, and the
`sigillum` entry under `backends` and its route under `routes`; for Vigil,
the `vigil` entry under `backends` and its route.

## Stamps (Sigillum)

Sigillum 0.3.0 or later is a backend (`sigillum-mcp`, no store): its tools
`sigillum_hash`, `sigillum_canonicalise`, `sigillum_verify`,
`sigillum_manifest` and `sigillum_verify_manifest` answer "is this file or
delivery unchanged since it was stamped" (`harness_ask` routes it to
`sigillum_verify`). It owns no feature in the ownership table and has no
switch variable.

## Stale processes (Vigil)

Vigil 0.1.0 or later (macOS and 64-bit Windows) is a backend (`vigil-mcp`): `vigil_list`,
`vigil_stale`, `vigil_show`, `vigil_expect`, `vigil_keep`, `vigil_snooze`,
`vigil_release` and `vigil_kill` answer "is a background process or wait
stuck" (`harness_ask` routes it to `vigil_stale`). It
keeps its own state folder outside any repository, shared by every project
(`~/.local/state/vigil`; on Windows `%LOCALAPPDATA%\vigil`), so it has no
`storage` setting, and it owns no
feature: the quiet-agent heartbeat watches agents, Vigil watches the
processes they start. Its hooks are its own (`vigil hook <event>`, listed
in Vigil's README) and sit beside the harness's in `settings.json`; the
harness does not run them.

## Start in a project

```sh
cd your-project            # a git repository
mem-harness init           # creates .swarmnotes, .libellus, .adsertio if missing
```

Current tools create their store on their first write, so `init` is only
needed for an older one that refuses a write without it; the agent can call
`harness_init` instead, and a store tool that fails for want of its store
names it. Then use Claude Code as usual. Tools appear as
`mcp__mem-harness__<backend>_<tool>`, for example `relatum_new`,
`stele_find_references`, `chisel_diff_impact`, `hub_acquire_lock`.
`harness_status` says per backend whether it can answer for this project and
what to call if not (for example `stele_index` on an empty index).

## Everyday commands

| Command | Does |
|---|---|
| `mem-harness brief [--agent NAME]` | Print the brief the hooks inject |
| `mem-harness ownership` | Which tool owns each feature, and what is hidden where |
| `mem-harness doctor [--json]` | Config, project, every backend binary, each backend's readiness, tools without annotations, workspace-local shadow-copy ban, and Contract 1 5-state `tool_ledger` |
| `mem-harness read-only-tools [--json]` | The allow-list line of read-only tools, to paste into an agent definition, and a reviewer's line that adds Probatio's seeded-fault tools |
| `mem-harness used-tools [--sessions N] [--top N] [--curated] [--json]` | This project's tools by calls in its newest N saved sessions (default all kept, 20), or the built-in curated 12-tool shortlist (`--curated`), ready to paste |
| `mem-harness print-config` | The built-in `harness.json` |

In a session:

| Tool | Answers |
|---|---|
| `harness_status` | Per backend: `ready` (true, false, or null when it cannot be asked), `state`, `summary`, `fix`; whether its server is up; `tools` (how many are listed of how many are on, and short-list entries that match nothing); `tool_ledger` (Contract 1 5-state `PASS\|FAIL\|NOT_INSTALLED\|UNSUPPORTED_ENV\|NOT_RUN`); `coordinator_non_ic`; `read_only_tools`, `allow_list`, `reviewer_allow_list` and `seeded_fault_tools`; jobs the harness is waiting on; calls this session; `seal_feed` (seals recorded in the hub, and the last one refused) |
| `harness_ask` | "Which tool answers this?" in your own words; up to three tools, each with its input schema, `how` to call it where the route says, and negative-trigger `do_not_use_for` -> `route_to` rerouting. A tool the short list leaves out comes with the `harness_call` that runs it |
| `harness_call` | Only with a short list: runs a tool that is on but not listed, `{tool, arguments}`, with the same reply and errors as the tool itself |
| `harness_template` | All 8 composable Role Kernels (`coordinator`, `scout`, `analyst`, `debugger`, `builder`, `runner`, `critic`, `steward`), `scout_brief`, and legacy cards (`reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`), optionally composed with Relatum `domain_packs` and Chisel Contract 5 `verification_contract` |
| `harness_lint_brief` | How much a brief makes an agent read: the files it names, about how many tokens (bytes / 4), the largest |
| `harness_brief` | The brief, read fresh |
| `harness_init` | Every missing note, board and claim store at once |

**Readiness, not liveness.** A server that is up may still hold an empty
index. Each backend's `ready` command (`<cli> ready --json`) is run in the
project with the server's environment, all at once, each within its
`timeout_s`. A tool older than the version in its `ready` setting is asked
`--version` first and never sent `ready`; it shows as
`unknown: upgrade <tool> to <version> or later`, never as ready. A map
behind HEAD is `ready` in Chisel 0.27, Wikifier 5.8 and stele-context 2.7,
since their next read brings it up to date and says so in its answer
(`map_refreshed`, `map_age`, `index_refreshed`); the brief shows how far
behind in the tool's words ("chisel: ready, 2 commits behind, the next read
call brings it up to date") and never asks for an update. An older tool's
`stale` is shown with its fix, as before. Those figures come only from a
check just made (`harness_status`, `doctor`, the session start). A brief
built from the session start's saved check (`_harness/ready.json`, used
for up to 6 hours: a sub-agent's brief, `harness_brief`, `mem-harness
brief`) states no distance and no commit: such a map is in the `ready:`
list, and one line says how old the check is, that the next read call
brings a map behind HEAD up to date, and that `harness_status` asks now.
`harness_ask` sends "is the index up to date", "how old is the map", "how
fresh is the code index", "is the snapshot stale" and the like to
`harness_status` (and `stele_doctor`, `chisel_stats`,
`wikifier_health` for one tool's view).

**A reviewer's allow-list.** An agent definition's `tools:` line admits only
what it names, and the whole-server wildcard (`mcp__mem-harness__*`) is
refused by the permission system. `allow_list` (and `mem-harness
read-only-tools`) is the line to paste instead: `Read, Glob, Grep` and every
tool marked `readOnlyHint: true`, by full name. A lane reviewer that seeds
faults also needs Probatio, whose tools are not read-only:
`reviewer_allow_list` (the second line of `read-only-tools`) is that line
plus the seeded-fault tools, and `seeded_fault_tools` says what each
writes: `probatio_mutate_diff` its out folder in the worktree
(`.probatio/diff/`) and mutant trees in Probatio's cache (with
`worktree_root` and `targetDir`; without them its baseline runs in the
package and writes its `target/`), `probatio_mutate_patch` mutant trees in
the cache and, with `faults`, the worktree's `.probatio/faults/`,
`probatio_cancel_job` nothing. The reviewer card and the review template
give the lane call: `probatio_mutate_diff {worktree_root, since:
"<base>...HEAD", targetDir}` with `estimate: true` first.

**Jobs that end on their own.** A long call that answers early with a
`job_id` is waited on by the harness (through that backend's `job_status`).
When the job ends, one record is written to the project's inbox, and the
next hook shows it; a failed or lost job comes first. A job the agent read
or cancelled itself is not announced.

**What runs behind the harness.** Every server and command the harness
starts gets `MEM_HARNESS=1` and `MEM_HARNESS_TOOL_PREFIX` (what the agent
sees before the tool's own name, for example `stele_`; empty for `relatum_get`),
so a tool's hints name its tools as the agent sees them. Every server also
gets every backend's store variable, so Adsertio finds the Trammel and Chisel
stores that `trammel:` and `chisel:` evidence points into.

## Configure

The config is read in three layers:

1. **Yours:** `$MEM_HARNESS_CONFIG`, else `~/.mem-harness/harness.json`, else
   the built-in one (`mem-harness print-config` prints it). Only this layer
   may name commands: `backends`, `stores` and `brief_sections`. On Windows
   `~` is `%USERPROFILE%`. Save the file as UTF-8 (a byte order mark is
   fine): Windows PowerShell 5.1's `>` writes UTF-16, which is refused, so
   use `mem-harness print-config | Set-Content -Encoding utf8 $HOME\.mem-harness\harness.json`.
2. **The project's:** `<project>/.mem-harness/harness.json`, laid over yours.
   Claude Code may open any repository, so this file may only pick one of
   your profiles (`profile`), change `brief` settings, set `main_agent`, and
   set the short list (`listed_tools`, which only hides tools from the list).
   Anything else is refused with an error, because it could run commands,
   switch tools off, or put text in the instructions the model reads.
3. **`MEM_HARNESS_PROFILE`** picks the profile. `lean` is the default, and
   `full` shows every tool that is not a duplicate.

The ownership table decides which tool owns a feature, and each backend's
`*_DISABLE` variable is computed from it. Each entry's `protect` list names
the owner's groups and tools that serve the feature. A trim that cannot take
effect, or would hide one of those, is an error: for example a trim on a
backend with no `disable_env`, or `locks` on the hub. A trim is one group or
tool name (letters, digits, `_`, `-`). Unknown keys are errors at every
level, so a typo such as `env_passs` cannot silently turn a setting off.

Settings added in 0.6.0 (all in your own layer):

| Key | Default | Does |
|---|---|---|
| `backends[].ready` | `{"command": ["<cli>", "ready", "--json"], "since": "<version>", "timeout_s": 5}` | How to ask the tool whether it can answer here; `since` is the first version that has it, named in the upgrade message |
| `routes[].also`, `routes[].phrases` | see `print-config` | More tools for a question, and the other ways agents put it; `harness_ask` matches both, the instructions show only `question` |
| `templates` | `plan_tokens` 300000, `handback_tokens` 350000, `texts` | What `harness_template` returns. `{tool_name}` is filled in, and a line naming a tool that is off is left out. The two figures are applied by the hooks and never shown: a line naming `{plan_tokens}` or `{handback_tokens}` is left out |
| `server_name` | `mem-harness` | The name you gave the server in `claude mcp add`, for `mcp__<server>__<tool>` in the allow-list line |
| `templates.roles` | `{}` | Sub-agent type -> role card (`builder`, `reviewer`, `finisher`, `checker`, `general`) for SubagentStart; types not named are matched by words (review, audit, check, finish, build, ...), else `general` |

Brief settings added in 0.6.0 (a project's `.mem-harness/harness.json` may set these too):

| Key under `brief` | Default | Does |
|---|---|---|
| `nudge_when` | `"rules"` | `rules`: the stop check asks only after a turn that edited a file in `nudge_paths` (a stated decision only leaves a note for the next prompt, since 0.7.1); `edits`: after any turn that changed files (0.5) |
| `nudge_paths` | `.claude/*`, `AGENTS.md`, `CLAUDE.md`, `.mem-harness/*`, `.swarmnotes/*`, `.github/workflows/*`, ... | Path patterns of configuration, rules and agent definitions; `*` matches anything, `/` included |
| `decision_words` | `decided`, `decision`, `we chose`, `from now on`, `ruled out`, `dead end`, `do not use`, ... | Whole words or phrases, any case, that make a final message "state a decision" (not in a negation, question, quote or report of a kept decision, nor someone else's; the built-in `decision`, `decided` and `do not use` forms only as a decision made here) |
| `save_paths` | `*/.claude/projects/*/memory/*`, `HANDOFF.md`, `ROADMAP.md`, `DESIGN.md`, `docs/design/*`, `docs/decisions/*`, `docs/adr/*` (and `*/` forms) | Files that keep decisions: an edit to one counts as a save and is never a rules change (0.7.1) |
| `protected` | `[]` | Files that cannot be edited autonomously (guards, allow-lists, gate tables), as path patterns; listed in the brief and actively hard-denied by `pre-tool` + `SubagentStop` |
| `coordinator_non_ic` | `false` | Optional Non-IC coordinator mode: strips/denies direct file writes by the coordinator/main agent so code edits go through builder subagents |
| `conditional_activation` | `true` | 0-token conditional root activation: pure non-coding Q&A prompts skip root brief injection (`{}`) while coding/repo prompts activate normally |
| `context_check` | `true` | Tell each agent once at `templates.plan_tokens` and once at `handback_tokens` |
| `feed_spend` | `true` | Feed token use to `libellus spend --stdin` at each stop (only where `.libellus` exists) |
| `ask_handback` | `true` | Ask a builder once for its `Claims:` and `Untested:` lines at its hand-back |

Brief settings added in 0.7.0 (a project file may set these too):

| Key under `brief` | Default | Does |
|---|---|---|
| `quiet_minutes` | `30` | Name a sub-agent to the main agent when it has made no tool call for this many minutes, and again at three times it; `0` turns the watch off |
| `first_edit_hint` | `true` | After an agent's first edit-tool call of a session, give it the `first-edit` template once (main agent and `general` sub-agents only) |

Brief settings added in 0.11.0 (a project file may set these too):

| Key under `brief` | Default | Does |
|---|---|---|
| `save_handbacks` | `true` | Save every sub-agent's final hand-back to `.swarmwork/handbacks/` (the report alone; `index.tsv` beside it says whose) and tell the lead where; a stop to wait on its own background work is not one |
| `handbacks_keep` | `200` | The most hand-back files kept; older ones are removed past it |
| `handbacks_days` | `30` | Hand-back files older than this many days are removed |

`brief.budget_chars` (8,000) sizes the brief; the session-start and
sub-agent-start hooks never give it more than 9,500 characters, so their
text stays under Claude Code's 10,000-character limit for hook context.
`harness_brief` and `mem-harness brief` use the whole budget.

The hint's text is `templates.texts["first-edit"]` in your own config; when
your config has no such kind, the built-in text is used.

The harness's own files for a project are under
`~/.mem-harness/projects/<project>/_harness/`: `inbox/` (finished jobs, one
JSON file each), `usage/` (calls per backend and tool, one file per
session, the last 20 kept), `ready.json` (the last readiness check, for
the briefs that do not run one) and `tools/<backend>.json` (what each
backend's server listed, under the disable list it was started with: the
hooks read it to leave out of their hints a tool switched off through its
group). The counts are per session: MCP does not say
which agent made a call.

### A short list of tools per project

Every session lists about 150 tools by name, and a project may use a
dozen. `listed_tools` (your config or the project's
`.mem-harness/harness.json`) names the ones to list; every other tool that
is on stays one step away:

```json
{ "listed_tools": ["vigil_*", "libellus_note", "libellus_get", "libellus_board", "relatum_new", "relatum_get"] }
```

- An entry is a tool's name as the agent sees it (`stele_find_references`,
  not `mcp__mem-harness__...`), or a prefix ending in `*` (`vigil_*`).
- `tools/list` then holds the tools that are on and match an entry, plus
  the harness's own `harness_*` tools, which are always listed. Unset, every
  tool is listed, as before. `[]` lists only the harness's own tools.
- `harness_call {tool, arguments}` runs a tool that is not listed, exactly
  as a direct call would: same arguments, reply and errors; the calls are
  counted under the tool's own name, and note and rule writes, jobs and the
  `harness_init` hint work as for a direct call. `harness_ask` answers with
  an unlisted tool's schema and the `harness_call` to make; a question that
  names an unlisted tool gets that tool first. The server's instructions
  say so in one sentence.
- Texts that name a tool the list hides say how to reach it: a role card,
  the first-edit hint and a `harness_template` text end with one line
  naming those tools ("Not in your tool list, so run them through
  harness_call {tool, arguments}: ..."), and the instructions put the
  routes to such tools after a line that says the same.
- The list can only hide. A tool that the profile, the ownership table,
  a backend's switch or `hide_tools` turned off is not listed and not
  reached by `harness_call`, whatever the list names.
- An entry that matches no tool that is on is reported by `harness_status`
  (`tools.unmatched`) and `mem-harness doctor`, with why: a misspelled
  name, a backend that has not listed its tools yet, or no such backend.
- `mem-harness used-tools` reads the project's saved call counts and prints
  the tools by calls and the setting of the top 12, ready to paste.
- **Reviewers' allow-lists.** An agent can call only the tools Claude Code
  was shown, so `allow_list` and `mem-harness read-only-tools` name only
  listed read-only tools. The read-only tools the short list hides are
  named beside it (`read_only_not_listed`, a `#` line, a `doctor`
  warning): add the ones a reviewer needs to `listed_tools`.
  `harness_call` is never in an allow-list: it reaches tools that write.

Measured with the built-in config (all 11 backends, profile `lean`):
`tools/list` is ~139.6 KB full; enabling the built-in curated 12-tool shortlist (`"listed_tools": "curated"`, `MEM_HARNESS_SHORTLIST=1`, or `mem-harness used-tools --curated`) cuts `tools/list` by ~85–90% down to ~16–20 KB while activating `harness_call` for every unlisted enabled backend tool.

### Section 2 evolution (v0.13.0)

- **8 composable Role Kernels (`RoleKernel x DomainPack`)**: `coordinator`, `scout` (+ `scout_brief` requiring `verified_absences` probe proof and `git log -S` / `git blame` fallback), `analyst`, `debugger` (5-part `S <- T <- P <- I <- D` root-cause dossier), `builder`, `runner`, `critic` (dual-input `UNTRUSTED INPUT` review, Writer Pushback Duty, Deterministic Disproof Filters `CONFIRMED`/`NEEDS_PROOF`/`HARDENING` capped at `P2`, Round-2 `RESOLVED | PARTIAL | REGRESSED | OPEN` delta scorecard, `PASS`-on-clean, tri-state `simplicity` verdict), and `steward`, composable with Relatum `<id>#<slug>` DomainPacks while preserving legacy cards (`reviewer`, `finisher`, `checker`, `handback`, `review`, `lead`).
- **Hard enforcement gates**: `pre-tool` actively denies `brief.protected` writes (no longer advisory-only) and Non-IC coordinator writes (`brief.coordinator_non_ic`); `SubagentStop` compares pre/post git snapshot deltas against declared `write_set` fail-closed (catching shell edits missed by editor-only `PreToolUse`); `Chisel` Contract 5 `verification_contract` (`R0`/`R1`/`R2`) is injected identically into `builder`, `runner`, and `critic`/`reviewer` cards; critic dispatch is short-circuited (`critic_invocations == 0`) while `Trammel`/`Chisel` mechanical gates are red; failed or timed-out subagent IDs are marked `DISPOSED` and refused on resume.
- **Routing, activation & closure**: `routes[].do_not_use_for` + `route_to` negative triggers demote wrong tools and redirect cleanly in `harness_ask`; `brief.conditional_activation` provides 0-token root activation on non-coding prompts; Two-Phase Closure enforces Phase 1 atomic commit strictly before Phase 2 derived index sync; `mem-harness doctor [--json]` checks workspace-local hook/rule shadow copies (`#9`) and emits the Contract 1 5-state `tool_ledger` (`PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN`).

### Where the tools keep their data

Nothing the backends store goes in your repository. Four of them would write a
folder there by default; the harness points each at a folder of its own,
outside the project:

| Tool | Holds | Kept in |
|---|---|---|
| stele | its search index (rebuilt from the code if lost) | the OS cache folder: `~/Library/Caches/mem-harness` (macOS), `~/.cache/mem-harness` (Linux), `%LOCALAPPDATA%\mem-harness\cache` (Windows) |
| chisel | test results, open issues, git analysis | `~/.mem-harness/projects` |
| trammel | plans, recipes, handoff notes | `~/.mem-harness/projects` |
| coordinationhub | locks, messages, handoffs | `~/.mem-harness/projects` |

Each project gets one folder under each, named after the project folder and a
hash of its path (`my-repo-3f2a…`), with a `project.json` saying which project
it is. The cache folder is skipped by backups and may be cleared by the
system: only the index lives there. `MEM_HARNESS_DATA_DIR` and
`MEM_HARNESS_CACHE_DIR` (absolute paths) move either one.

- `mem-harness doctor` shows the folders, and warns about store folders that
  tools left in the project before.
- `mem-harness env` prints the same variables for your shell, so a tool you run
  by hand (`chisel issues`, `trammel status`) uses the same data:
  `eval "$(mem-harness env)"`, or `mem-harness env --powershell | Invoke-Expression`.
- `mem-harness projects` lists every project's folders with their size, and
  marks those whose project is gone. After renaming or moving a project, run
  `mem-harness projects move <old path> <new path>`; `mem-harness projects
  forget <path or id>` deletes a project's data.

The memory stores you create on purpose (`.swarmnotes`, `.libellus`,
`.adsertio`, through `harness_init`) stay in the project or above it, where
their tools look for them.

As a safety net, the harness lists every store folder name (`git_exclude` in
the config, which also names Probatio's `.probatio` and `.swarmwork`, the
scratch folder beside the notes store for working files that are not notes)
in the repository's `.git/info/exclude`. That file belongs to your
clone and is never committed, so a store folder a tool writes anyway still
cannot be committed by accident. In a linked worktree it is the main
repository's file, shared by every worktree; the first write there is said
once in the next session start's brief.

### Adding a tool or a third-party MCP server

Add a backend to your own config. A server that runs over stdio needs only
this:

```json
{ "name": "docs", "command": "npx", "args": ["-y", "some-mcp-server"],
  "handshake_s": 60, "env_pass": ["SOME_API_KEY"], "hide_tools": ["delete_*"] }
```

Its tools appear as `docs_<tool>`. The optional settings:

| Setting | Does |
|---|---|
| `handshake_s` | how long to wait for it to start (default 20) |
| `call_s` | the cap on one call (default 3600) |
| `env_pass` | gives it only the basic system variables plus these, instead of your whole environment. Use it for servers you did not write. |
| `keep_children` | leave processes the server started running when it stops (normally everything it started is stopped with it: its process group on Unix, its job object on Windows) |
| `storage` | keep the server's store outside the project: `{ "kind": "data", "env": "ITS_STORE_VAR" }`, or `"arg": "--its-store-flag"` for a flag. `kind` is `cache` (rebuildable, in the OS cache folder) or `data` (in `~/.mem-harness/projects`). Add its folder name to `git_exclude` too. |
| `hide_tools` / `only_tools` | the proxy hides tools itself, so this works for servers that have no `*_DISABLE` variable. A pattern matches the server's own tool name, or that name after `strip_prefix`. `*` is a wildcard. |

A remote server works through a stdio bridge such as `mcp-remote`. The
harness has no dependencies, and Rust's standard library has no TLS, so it
does not speak HTTPS itself.

To add the tool's output to the brief, add an entry to `brief_sections`:

```json
{ "name": "docs_status", "parse": "text", "heading": "## Docs", "command": "docs-cli", "args": ["status", "--agent", "{agent}"], "weight": 10 }
```

If the tool keeps a store that `mem-harness init` should create, add it to
`stores`.

## Roll back

Restore the `.bak-mem-harness-*` copies of `~/.claude.json` and
`~/.claude/settings.json`, which you made by running the step 0 commands that
`mem-harness install` prints, and restart Claude Code. Without a backup, run `claude mcp remove --scope user
mem-harness`, delete the `mem-harness hook` entries from
`~/.claude/settings.json`, and add back the per-tool servers.
