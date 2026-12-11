# Changelog

## 0.12.0 (2026-12-11)

From the Specula lead's entries of 2026-12-10 and 2026-12-11 and the owner's priority review of what goes stale (`HARNESS_LOG_REPORT.md`): nothing shown as current may be stale without saying so.

**Upgrading:** no new hook event and nothing to re-install in `settings.json`. The companion releases of the same day are Libellus 1.9.0 (a `context` note is the agent's one current state; writing one retires the older), Chisel 0.27.0 (its map follows HEAD at the next read; `ready` no longer says stale), Vigil 0.2.0 (waits held busy beside their owner's task, the `polling` finding, the SubagentStop hold that says "end your turn"), Probatio 0.12.0 (`worktree_root` and `targetDir`, the table first), Wikifier 5.9.0 (edits on disk refresh the map at the next lookup) and stele-context 2.7.0 (lookups refresh a stale index and say so); older ones still work, an older tool's `stale` keeps its fix. A `~/.mem-harness/harness.json` of your own keeps loading; copy from `mem-harness print-config`, under `templates.texts`, the `builder`, `reviewer`, `finisher`, `handback`, `review` and `lead` texts (the lane's Probatio calls, the long-run words, the state line, no update after a merge), and under `routes` the entries whose `tool` is `probatio_mutate_diff` and `probatio_mutate_patch` (their new `how` and phrases) and the new one whose `tool` is `harness_status` (freshness questions); under `brief_sections`, `hub_open_work` now asks for `--limit 12` (6 still works). The reviewer's allow-list needs no config: paste the second line of `mem-harness read-only-tools` into the reviewer's agent definition.

Slice B: the harness follows this round's releases of the tools behind it.

- **Libellus 1.9's state slot.** A `context` note is now the agent's one current state, and writing one retires the older. PostCompact sent the "Not yet recorded" lines with no kind as `context`; they are sent as `finding`, and so is a line written `context: ...` (an unsaved line is not a state). Test: `compact_lines_never_take_the_state_slot`.
- **A retired state is no current state.** The record-file line (0.11.0) compared `HANDOFF.md` with Libellus's newest state note even when a later note had retired it (`superseded: true`); with the newest one retired there is now no current state and no line, and an older state is never taken in its place (as Libellus's brief says "none current"). Test: `a_retired_newest_state_is_no_current_state`, on the frontmatter the 1.9.0 build writes.
- **The state line stays with its heading.** When the brief is trimmed, a section kept its first line and then whole lines in order, so Libellus's `## Current state` could show with its state line cut off. The section's head, through the first line under that heading (the state, 1.9's `- none current` or `- none shown`), is now kept together: the floor every section is given covers it, and a trim that cannot keep it shows only the first line and the trim marker. Libellus 1.9's longer briefs (project lines, "Old questions", the Spend line gone when no agent is recent) are cut at whole lines as before. Test: `the_state_line_is_never_cut_from_its_heading` (every budget from 300 to 4,000 characters).
- **A map behind HEAD is ready, with how far, and no update call** (P2). Chisel 0.27, Wikifier 5.8 and stele-context 2.7 report a map behind HEAD as `ready` with the distance in the summary, because their next read brings it up to date. Such a tool went into the brief's plain `ready:` list, its distance unsaid; the brief now shows the short true part in the tool's words: "- chisel: ready, 2 commits behind, the next read call brings it up to date", "- wikifier: ready, behind the last commit, the next lookup refreshes it", "- stele: ready, HEAD is now c52b0047: the next lookup refreshes it." An older tool's `stale` keeps its line and fix (its next read does not catch up). The lead's loop no longer says "After a merge -> stele_index; chisel_update": the maps catch up at their next read and say so. Test: `a_map_behind_head_is_ready_with_its_distance_and_no_update_call` (Chisel's and Wikifier's texts from their release builds, stele's from its builder's hand-back).
- **New answer shapes pass through.** Chisel's `map_refreshed`, `map_age` and `auto_update_job_id` (a list reply wrapped as `{"items": [...]}`), Wikifier's `map_refreshed` on an error reply, stele's `index_refreshed` and its `building` answer for a long refresh reach the agent unchanged, and none starts a job watch (nothing needed changing; guard test `refresh_notes_and_a_building_answer_pass_through_unwatched`).
- **Probatio for a lane reviewer** (2026-12-11: "it is not on the reviewers' allowed list and reads the main checkout"). The reviewer card, the review template, the builder card, the builder's hand-back template and the lead's loop name the lane call, `probatio_mutate_diff {worktree_root: <worktree>, since: "<base>...HEAD", targetDir: <worktree>/target}` with `estimate: true` first, and `probatio_mutate_patch {worktree_root: <worktree>, faults: [...]}` for chosen seeds, where they said to seed faults with no worktree. `harness_ask` gives a route's new `how` with its tool: "which changed lines does no test hold in this lane" gets `probatio_mutate_diff` with that worktree form. Tests: `cards_say_end_your_turn_and_seed_faults_in_the_lanes_worktree`, `a_lane_question_gets_the_worktree_form`.
- **A reviewer's allow-list with the seeded-fault tools.** Probatio's tools are not read-only, so they stay out of `allow_list`, which keeps meaning "writes nothing". A class of their own, `seeded_fault_tools`, names `probatio_mutate_diff` (writes its out folder in the worktree, `.probatio/diff/`, and mutant trees in Probatio's cache; with `worktree_root` and `targetDir`, nothing else, `targetDir` only read), `probatio_mutate_patch` (mutant trees in the cache; with `faults` also the worktree's `.probatio/faults/`) and `probatio_cancel_job` (nothing). `reviewer_allow_list` is the read-only line plus those; `harness_status` and `read-only-tools --json` give both, and `read-only-tools` prints the reviewer's line second with a `#` line per tool saying what it writes. Test: `a_reviewer_line_adds_the_seeded_fault_tools_and_the_read_only_line_stays_honest` (on the 0.12.0 build's annotations).
- **Probatio's table-first answer.** Probatio 0.12 answers a finished job with two text items, the table first and the JSON second. The reply is passed on unchanged, directly and through `harness_call`, and the job watch and inbox line read the JSON item, never the table (guard test `a_table_first_reply_passes_through_and_its_job_is_read_from_the_json_block`, shaped from a real reply of the 0.12.0 build). Its `--version` (the version in `summary`) is read.
- **One rule for long runs.** The builder, reviewer and finisher cards and the review template say, in the words the Specula lead found missing and as Vigil 0.2.0's polling nudge and SubagentStop hold say: start the run in the background, start at most one wait, then end your turn: you will be told when it ends. Never a loop of short waits. ("Long work: start it once and wait for it; never poll" was read as a loop of waits.) The lead's loop says to brief it so.
- **A sub-agent that stopped to wait and was never woken is named.** With slice A an interim stop is silent, and it removed the agent from the quiet watch until its next call, so an agent whose work ended without waking it (or whose work hung) was never named. The stop now restarts its quiet record from the stop with the ids it waits on; while Vigil shows one of them running it is not named, and past `brief.quiet_minutes` with none running (or no Vigil to ask) the lead hears "no tool call since it stopped N minutes ago to wait on its own background work (ids); Vigil shows none of it still running, so it may never be woken". Vigil 0.2.0's `..., shell exited <code>` state now counts as ended, here and in slice A's interim test; its `busy, beside <id>` and remote-watcher states as running. Tests: `an_agent_that_stopped_to_wait_and_was_never_woken_is_told`, `vigil_can_say_a_task_ended`.
- Tests: `role_cards_state_no_figure_and_skip_tools_that_are_off` now expects the builder card's worktree form of `probatio_mutate_patch`.
- Checked against the real builds of the day (by path, stores in a scratch folder): Libellus 1.9.0 (the retired state's frontmatter and brief lines), Chisel 0.27.0 and Wikifier 5.9.0 (`ready --json` behind HEAD, Chisel's `{"items": [...], "map_refreshed"}` reply), Probatio 0.12.0 (`tools/list` annotations, `mutate_diff {worktree_root, since}` through this build's MCP server: both content items reached the client unchanged, table first; `read-only-tools` with only Probatio configured printed the reviewer's line and what each tool writes), Vigil 0.2.0 (`vigil list --all --json`). stele-context 2.7.0 by its builder's stated shapes (its release binary was not built yet).
- Measured (Windows, release builds of 5e8d2fe and of this change run in turn, 25 runs per case, two rounds, a scratch git project, state and Vigil folders of their own; the machine was building for other agents, so only the pairs compare; median of each round): post-tool of a sub-agent (now also removes its `.wait`) 17 and 21 ms before, 15 and 18 ms after; post-tool of the main agent with the quiet check due and a quiet agent 32 and 32 ms before, 25 and 27 ms after; the same with an agent waiting on its own work past the figure 29 and 55 ms before (it was never looked at), 96 and 277 ms after (Vigil's `list` is asked, at most once per 3-minute check and only for such an agent); subagent-stop at an interim stop with the host's list 55 and 22 ms before, 22 and 96 ms after (one more small file; the spread is the machine's load).

Slice C: what a combined test of the round's builds found behind slice B (faults F2, F3, F4, F7).

- **Finished notes are no longer open work** (F2). The seal feed sent every Libellus and Relatum `{ref, stamp}` to the hub as it was, and the hub keeps a seal without a state as `open`; closing was never fed, not even for `libellus_resolve` by id (a new stamp, still open) before this round. So the session start's "Open work: 6+ open (...)" listed answered questions, findings, decisions and retired states. Each seal now carries the note's state: an open question `open`; any closed note `done`, delivering the note at its stamp; a state retired by a newer one (Libellus 1.9's `retired`) `superseded` by the note that retired it; a Relatum note after `relatum_supersede` `superseded` by the new one (Relatum's server wraps that reply in `result`, which is read). Notes a reply names without their state (a batch's items, `retired` ids, the `ids` of `libellus_resolve` by `lane` or `keep`) are read with `libellus_get` first. Feeds now reach the hub in the order of their writes (they ran on threads of their own, and a note's open seal could land after its resolve). A builder's `done` seal check ignores `libellus:` seals (a closed note is not a delivery). `libellus_plan`'s `closed` tasks never had seals; Adsertio's verdicts are not fed. Tests: `closed_and_retired_notes_are_sealed_closed`, `retired_and_lane_resolved_notes_are_read_and_sealed_closed`, `seals_reach_the_hub_in_the_order_of_their_writes`, `writes_feed_their_seals_to_the_hub` (resolve rows now expected `done`).
- **Seals already wrong in a hub are not shown.** Before a seal is named under "Open work", its note is checked where it lives: `libellus get` for a `libellus:` seal (all at once, about 20 ms each), the Relatum store for a `relatum:` seal; a closed, retired or superseded note is left out, the count is of the seals still open (`N+` when the hub has more), and `hub_open_work` lists 12 seals to check instead of 6. This also covers notes closed outside the harness. On the combined test's kind of store the line went from "5 open (f/one, q/open, q/cut, state/main-two, state/main-one)" to "1 open (q/open)". Test: `open_work_leaves_out_seals_whose_notes_are_closed`.
- **Cached readiness states no distance and no commit** (F3). After a session start and one more commit, a sub-agent's brief, `harness_brief` and `mem-harness brief` still said "chisel: ready, 2 commits behind" and "stele: ready, HEAD is now e70b47a8", read from `_harness/ready.json` (kept up to 6 hours), while `harness_status` said otherwise. Lines built from that file now put such a map in the `ready:` list, show an older tool's `stale` without its summary, and end with "- Readiness as of the session start 12 min ago: a map behind HEAD is brought up to date by the next read call; harness_status asks now." `harness_status`, `doctor` and the session start keep the figures. Asking the tools again at a sub-agent's start was not taken: eleven `ready` commands would add most of a session start's cost to every sub-agent. Tests: `a_saved_check_states_no_distance_or_commit_and_says_its_age`, `session_start_tells_readiness_jobs_and_last_use` (fails without the change: the sub-agent's brief said "2 commits behind").
- **`harness_ask` answers freshness questions** (F4). "is the index up to date", "is the map up to date", "is the index stale", "how old is the map" matched nothing, or Vigil on the word "stale". A new route sends them to `harness_status`, then `stele_doctor` and `chisel_stats`; its `how` names `wikifier_health` too and says that the read tools (stele-context 2.7, Chisel 0.27, Wikifier 5.9) refresh a map behind HEAD themselves and say so in the answer. "is a background process stuck" still goes to Vigil. The route is not in the server's instructions (their first line names `harness_status`; the 2,000-byte cap has no room). Test: `a_freshness_question_gets_harness_status_not_vigil`.
- **Small texts** (F7). The footer "Verdicts and rules above were read just now; re-read them ..." is printed only when a Relatum rule or an Adsertio claim is shown above it. The brief's heading is never printed alone: no section at all gives an empty brief, and a budget too small for any section gives one line under the heading that says so. The README and DESIGN `tools/list` figures are measured again (the 0.11.0 way: the built-in config, all eleven backends, profile `lean`, with this round's builds): **139,655 bytes for 157 tools** (was 135,062), 16,297 bytes for 19 with a twelve-tool list (`vigil_stale`, `vigil_list`, `vigil_show`, `libellus_note`, `_get`, `_ls`, `_resolve`, `_board`, `_brief`, `relatum_new`, `_get`, `_ls`), 3,547 bytes for the 7 with `[]`. Tests: `the_footer_needs_a_rule_or_verdict_and_the_heading_is_never_alone`, `tiny_budget_drops_sections`, `start_hooks_stay_under_the_hook_text_limit` and `chisel_output_cannot_forge_headings_either` (no footer after their sections now).
- Checked against the real builds (by path, every store and data folder in a scratch folder): Libellus 1.9.0 (`note`, `resolve` by id, `items`, `lane` and `keep`, a batch, `retired`, `get` of a retired note), Relatum 1.7.1 (`supersede` through its MCP server), CoordinationHub 1.6.1 (`seal_put` states, `seals`), stele-context 2.7.0 and Chisel 0.27.0 (`ready --json` behind HEAD), and the 0.12.0 build of 5533ecb beside this one.
- Measured (Windows, release builds of 5533ecb and of this change run in turn, 15 runs each, two rounds, a scratch git project with Libellus, Relatum, hub, Stele and Chisel stores and 12 open seals to check; the machine was building for other agents, so only the pairs compare; median): session-start 259 and 229 ms before, 265 and 236 ms after; subagent-start 180 and 155 ms before, 191 and 177 ms after (the open-work check: one `libellus get` per listed Libellus seal, in parallel, beside the other sections).

Slice A: three hook fixes.

- **A stop to wait is not a hand-back** (2026-12-10 item 2, 2026-12-11 item 3: five "handed back" lines in ten minutes, three files for one agent, none a report). A sub-agent that ends its turn to wait on background work of its own ("Waiting for the build's notification.") now saves no file, tells the lead nothing, and is not asked for anything by the stop check; the stop after its work reports saves the one file. Its own tasks are read from its session record (a tool result opening with "Command running in background with ID: X", "... moved to the background (ID: X)" or "Monitor started (task X"); one still runs when the stop's `background_tasks` list (undocumented, Claude Code 2.1.337 and later) lists it `running`, or, without that list, when the record has no notification with a status for it, no `TaskStop` of it, it is not a Monitor past its expiry, and Vigil (when configured) does not show it ended. Works without Vigil. A `SubagentHandback` call ends the run whatever still runs. An interim stop keeps the agent's start time (it was dropped at every stop, so the final stop's claim count and done-seal check lost it) and takes it out of the quiet watch until its next tool call. New module `mh_hooks::background`.
- **The hand-back file is the report alone** (2026-12-11 item 8: "seven header lines I strip by hand before filing it"). `.swarmwork/handbacks/<time>-<slug>.md`, the slug being the task description the lead gave the agent (`description` in its `agent-<id>.meta.json`), else the agent's name: `20261210T191500Z-skin-widths-build-item-2.md`. Agent, type, agent id, time and where the text came from go to `index.tsv` beside the files (one line each; pruning drops the lines of removed files), and the lead's line now names the type and description. Unchanged: the same text is never saved twice, `handbacks_keep` and `handbacks_days`, the temporary file and the rename retried while Windows holds it. Files saved before keep their header.
- **The decision note fires on a decision, not on the word** (2026-12-11 item 7: "right twice and wrong more often"). Most of the report's section 13.2 was in since 0.7.1 (saves through the memory folder and `brief.save_paths`, a commit as recorded, negations and questions skipped, a note at the next prompt instead of a block). What was left, from the sentences it fired on in the sessions of 2026-12-05 to 12-11 (all now tests): the built-in words count only as a decision this agent makes in that message. Not someone else's ("as you decided", "your decision", "you ruled out"), not a past one ("what I had decided", "the meshing decision", "each decision"), not a phrase ("the scripts do not use"). "My decision: ...", "I decided to ...", "Decision: ...", "We've decided", "Do not use X" still count. The "already kept" words (`already`, `saved`, `committed`, ...) now count within six words of the match, not anywhere in the sentence ("I decided to read everything ..., as the code already does" was missed). Words a project adds get the common checks only.
- **A word never blocks a stop.** Under `"nudge_when": "edits"` a turn that committed its work was still blocked (a commit counted only in `"rules"` mode); it now lets the agent stop. Blocking stays for a turn that changed files it should record, saved nothing by any save tool or save path, and made no commit.
- Measured (Windows, release builds of 0.11.0 and of this change run in turn, 25 runs each, a scratch git project with a Libellus store, real sub-agent records of 4.5 MB (final, ending in `SubagentHandback`) and 3.5 MB (cut where its batch was still running), the installed tools, state and Vigil folders of its own). The machine was building for other agents throughout, so every figure is many times the 0.11.0 ones and only the pairs compare; median, then minimum. subagent-stop at a final stop 1495 / 478 ms before, 1631 / 501 ms after (the interim scan of the record's tail it already read); at an interim stop with no host list 617 / 443 ms before (it saved a file), 362 / 271 ms after (it saves nothing and skips the stop check; Vigil's `list` is asked); with `background_tasks` 1049 / 721 ms before, 657 / 323 ms after; stop (main, a decision sentence) 1272 / 597 ms before, 1244 / 486 ms after; post-tool of a `SubagentHandback` (the save, now with the meta file read and the index line) 158 / 111 ms before, 169 / 99 ms after; post-tool of the main agent (unchanged path) 152 / 99 ms before, 129 / 105 ms after.

## 0.11.0 (2026-12-10)

From the Specula lead's entries of 2026-12-09 (`HARNESS_LOG_REPORT.md`).

**Upgrading:** no new hook event and nothing to re-install in `settings.json`. The companion releases of the same day are Probatio 0.11.0 (the `faults` list on `mutate_patch` that the templates name), Libellus 1.8.0 (partial batches with `refused`, ages in the brief), Wikifier 5.8.0 (a map behind a commit refreshes itself; `ready` no longer says stale) and Vigil 0.1.0; older ones still work. A `~/.mem-harness/harness.json` of your own keeps loading; its role-card lines naming `{plan_tokens}` or `{handback_tokens}` are left out from now on (delete them), and it gets the new Probatio lines and route phrases only when you copy them from `mem-harness print-config`.

- **Every sub-agent's hand-back is saved to disk** (`brief.save_handbacks`, default on). A `SubagentHandback` report is saved at its PostToolUse; otherwise SubagentStop saves the agent's own record's `SubagentHandback` message, else `last_assistant_message`, else the record's last text. One file per hand-back in `.swarmwork/handbacks/<time>-<agent>.md`, with a header (agent, type, agent id, time, where the text came from), written to a temporary file and renamed, the rename retried for up to 1 s while Windows holds the file (os error 5 or 32). The same text is never saved twice; a stop that is held and comes back with a changed message is saved again. Old files go past `brief.handbacks_keep` (200) or `brief.handbacks_days` (30). The lead's next tool call or prompt says one line per hand-back: who, where the report is, and, when the project has an Adsertio store, the claims that agent wrote since it started and how many carry evidence. Role cards say the final message is saved there.
- **The builder hand-back check reads the report.** After a `SubagentHandback` call, `last_assistant_message` is only the closing text, so a builder whose report had `Claims:` was asked for them anyway; the check now reads the saved report.
- **No token figure is shown to any agent.** Role cards, `harness_template` texts and the context check state no count, limit or share. The figures stay in config and are applied from outside: at `templates.handback_tokens` a sub-agent is told, without numbers, to hand back now, and its lead hears once that it reached its hand-back line; at `templates.plan_tokens` the agent hears nothing and its lead hears that it passed its plan line; the main session's message (0.6.1) keeps its advice and loses its figures. `harness_lint_brief` still estimates a brief's reading.
- **Probatio's seeded faults in the templates.** The builder and reviewer cards, the review brief and the lead's loop name `probatio_mutate_patch faults=[{file, line, replacement}] tests=[...]` where agents seeded faults by hand; `harness_ask` routes "seed these faults", "sed a fault in and run the narrow test" and similar to it.
- **The first-edit hint and the role cards no longer name a tool switched off through its group.** The MCP server keeps what each backend listed, under the disable list it was started with, in `<harness>/tools/<backend>.json`; the hooks trust it while the disable list is the same (before the first listing they know only tools disabled by name, as before).
- A job summary longer than 300 bytes is left out of its inbox line rather than cut; the line names the call that returns it.

- **A short list of tools per project** (field report of 2026-12-09, second entry, item 3: about 150 tools listed every session, about six used). New setting `listed_tools`, in your config or a project's `.mem-harness/harness.json` (the one setting a project file gains, because it can only hide tools from the list): tool names or `<backend>_*`. When set, `tools/list` holds the tools that are on and match, plus the harness's own `harness_*` tools; unset, nothing changes. Example: `{"listed_tools": ["vigil_*", "libellus_note", "libellus_get", "relatum_new"]}`.
  - **`harness_call {tool, arguments}`** (only with a short list) runs any other tool that is on, through the same path as a direct call: same arguments, reply and errors, counted under the tool's own name, with the seal feed after note and rule writes, the job watch and inbox, the `harness_init` hint, the start of a backend that failed, and cancellation by the request id. A tool that is off stays off. `harness_ask` gives an unlisted tool's schema with the `harness_call` to make, and puts an unlisted tool named in the question first. The server's instructions say so in their `harness_ask` sentence (with the built-in config two route lines give way to it; `harness_ask` still has them).
  - `harness_status.tools`: how many tools are listed of how many are on, the list, and each entry that matches no tool that is on, with why; `mem-harness doctor` prints the same. A misspelled entry is never ignored in silence.
  - **`mem-harness used-tools [--sessions N] [--top N] [--json]`**: the project's tools by calls in its saved usage records (newest N sessions, default all 20 kept), and the setting of the top N (default 12), ready to paste.
  - Reviewers' allow-lists (`allow_list`, `mem-harness read-only-tools`) name only listed tools, since an agent cannot call a tool Claude Code was not shown; the read-only tools the short list hides are named beside it (`read_only_not_listed`, a `#` line, a `doctor` warning; the whole list in `read-only-tools --json`), with the fix: add them to `listed_tools`. `harness_call` is not read-only and is never in the line.
  - `notifications/tools/list_changed` is now sent only when a listed tool comes or goes; the list itself is read once at start, so the setting never changes it while the server runs.
  - Measured (Windows, debug build, the built-in config with all eleven backends installed, profile `lean`): `tools/list` is **135,062 bytes for 157 tools**; with a twelve-tool list (`vigil_stale`, `vigil_list`, `vigil_show`, six `libellus_*`, three `relatum_*`) it is **16,994 bytes for 19 tools** (the 12 and the 7 `harness_*` tools), 87% less; with `[]`, 3,581 bytes for the 7.
- `harness_ask` says so when a route matched but its tool is not loaded (the backend is still starting, or is switched off) instead of "no route matched; ask again in other words". Seen when the question came in the server's first moment, before any backend had listed its tools. The tool is still not named: one that is off is never offered.
- **Whole lines or none** (second entry, item 4: "A cut line tells less than no line"). Every text the harness puts on a line of the brief (tool errors, rule and claim summaries, log headings, refused stores, the hub's plan and seals, readiness summaries) is shown whole, or cut after a sentence or clause end with "(cut; <call> gives the rest)", or left out with "(too long to show; <call> gives it)"; nothing ends inside a word any more. Readiness keeps a tool's summary and fix whole up to 1000 characters for `harness_status`; the brief shows at most 200 characters of a summary and never a cut fix.
- **Compact notes keep the whole line.** A "Not yet recorded" line longer than Libellus's 200-character summary was cut with `…`; now its sentences that fit (else its words that fit) are the summary and the whole line is the note's `body` (Libellus 1.7 takes `body` in a batch).
- **Libellus 1.8's partial batches.** A `libellus note` batch with a bad item now writes the good ones, exits 0 and lists the rest under `refused`. PostCompact used to count every item saved on exit 0; it now reads `refused`, sends again only those (never one that was written), alone, and only when a shorter summary meets the `limit` the item broke (summary cut to it at a word end, whole text in the body), and reports the rest with their reasons. Libellus 1.7, which refuses the whole batch, is handled as before (each line alone).
- **Hook text stays under Claude Code's limit.** Claude Code keeps a hook's `additionalContext` or `systemMessage` of more than 10,000 characters in a file and shows the model only the path and a 2,000-character preview (hooks reference, "JSON output"). The session-start brief (startup, resume, clear and compact) now gets at most 9,500 characters whatever `brief.budget_chars` says (8,000 by default, up to 100,000), and a sub-agent's brief 9,500 less its identity line and role card: fewer whole lines, each trimmed section naming its tool. Every hook reply passes one guard before it is written: a field still over the limit keeps its whole lines that fit and ends with a line saying how many were left out and where they are. `harness_brief` and `mem-harness brief` keep the whole budget.
- **A record file ahead of Libellus's state** (first entry, item 3; second entry, item 1 and its correction). When `HANDOFF.md`, `ROADMAP.md` or `DESIGN.md` (the `brief.save_paths` entries naming one file) changed more than a day after Libellus's newest state note for the main agent, the main brief's Setup says so in one line naming both, with the call that writes a fresh state. Libellus's own ages and "older than the newest decision" line are not repeated. The notes are read newest-changed first and the scan stops early: 1.2 ms on a copy of a live store of 331 notes (Windows, release), 13 ms when all files have one time (a fresh copy), on its own thread beside the brief's sections.
- **Texts that name a tool the short list hides say how to reach it.** With `listed_tools` set, a role card, the first-edit hint and `harness_template` texts end with one line naming the tools they name that are not listed: "Not in your tool list, so run them through harness_call {tool, arguments}: ...". The server's instructions put routes to such tools after one line, "Not in your tool list; run these through harness_call:".
- **A sub-agent's brief no longer sends it to `harness_init` for nothing.** Without a recent saved readiness check it said "Not created yet here: relatum, libellus, adsertio. Call harness_init once before writing notes or claims", but the tools make their stores on the first write since 0.6.0. It now says the first note, rule or claim makes each, and to call `harness_init` only if that call fails. With a readiness check, a store whose tool is too old still gets the `harness_init` line.
- Docs: the README describes the hand-backs on disk and their three settings, that no figure is shown to agents, and the saved tool lists; DESIGN covers this round.
- Measured (Windows, release build, a scratch project with all eleven tools installed, a 4 MB session record): post-tool 6.4 ms median for the main agent and 6.6 ms for a sub-agent (40 runs each; about 6 ms before today); subagent-stop 158 ms median (15 runs), of which the hand-back save is about 12 ms (146 ms with it off; 6.4 ms with the stop check, spend feed, hand-back ask and save all off, the rest being the stop check's git and tool runs); session-start 312 ms median (6 runs: eleven readiness checks and the sections, in parallel); subagent-start 180 ms median.
- Tests: the MCP server's saving of each backend's offered tools (`<data>/tools/<backend>.json`) is checked at the proxy level.
- Tests: `a_hung_server_behind_a_wrapper_is_stopped_at_the_handshake_timeout` allows 6 s for the wrapped fake to start, not 2 s; it failed once in the 0.10.0 release job on a loaded Linux runner, before anything was published.

## 0.10.0 (2026-12-08)

**Upgrading:** install Vigil 0.1.0 or later (`cargo install --git https://github.com/IronAdamant/Vigil --locked`) and add its hooks from Vigil's README; without it the backend shows as not installed and the rest works. A `~/.mem-harness/harness.json` of your own needs the `vigil` entry under `backends` and the route whose `tool` is `vigil_stale`, from `mem-harness print-config`.

- **Vigil is a backend.** `vigil-mcp` over stdio, readiness from `vigil ready --json` (0.1.0), no `storage` (its state folder is its own, outside any repository and shared across projects), no switch variable, tools exposed as `vigil_list`, `vigil_stale`, `vigil_show`, `vigil_expect`, `vigil_keep`, `vigil_snooze`, `vigil_release` and `vigil_kill`. It owns no feature. `harness_ask` routes "is a background process or wait stuck" to `vigil_stale` (also `vigil_list`, `vigil_show`, `vigil_kill`). Vigil's own hooks stay separate entries in `settings.json`; the harness does not start Vigil from its hooks.
- **Checked with Vigil on Windows and macOS.** Vigil's `main` of 8 December 2026 (still 0.1.0) watches processes on 64-bit Windows too, where its state folder is `%LOCALAPPDATA%\vigil`. Every `vigil_*` tool was run through the harness in a live Claude Code session on Windows against that build: `harness_status` (ready, 8 tools), `harness_ask`, list, show, expect, keep, snooze, release, stale and kill, and a wrong argument or id comes back as the tool's own error. `vigil_list` takes `since` there (groups that ended within a duration); the harness passes a backend's schema through, so nothing changed here for it.
- Tests: the fake MCP server's stuck modes (`FAKE_IGNORE_EOF`, `FAKE_STARTUP_HANG`) exit on their own after 60 s (`FAKE_LINGER_SECS`). They slept forever, so a test run cut short before the backend stopped them left them running: two were found 12 days later, orphaned, their worktree deleted.
- Docs: the edit check's cost, measured again on 0.9.1 with CoordinationHub 1.6.1 (macOS, release build, 50 denied edits, the whole `mem-harness hook pre-tool` including the hub's start): median 18.1 ms, at most 19.9 ms. The 0.8.0 figure below (about 25 ms, 20 runs) was the first measurement; the README now gives about 20 ms.

## 0.9.1 (2026-12-06)

**Upgrading:** nothing to merge, no new hook event, no config change. A copy installed with cargo or from a release archive keeps working; to move to npm, `npm install -g @iron_adamant/mem-harness`, run `mem-harness install` and replace the paths in the MCP entry and the hooks.

- **On npm.** `npm install -g @iron_adamant/mem-harness` installs a Node launcher (`mem-harness`) and, as an optional dependency, the native binary for the platform: `@iron_adamant/mem-harness-linux-x64`, `-linux-arm64`, `-darwin-x64`, `-darwin-arm64` or `-windows-x64`. The release workflow publishes them after the GitHub Release, with provenance (an `NPM_TOKEN` secret if npm accepts it, else trusted publishing), and a manual run republishes an existing release.
- **In the MCP Registry** as `io.github.IronAdamant/mem-harness` (`server.json`: the npm package, run with the argument `mcp`, stdio). The release lists it after npm serves the new version.
- **`install` under npm.** It prints the native binary in the platform package, so hooks never start Node, and under a global install that path has no version in it and survives `npm install -g` upgrades. Run from a package runner's cache (`npx`, `pnpm dlx`, `bunx`), it warns on stderr that the path will not last and names `npm install -g`, then prints the settings as before.
- **Linux arm64 release archive.** The release now builds `aarch64-unknown-linux-gnu` beside the other four targets; archives keep their names, `mem-harness-<version>-<target>.tar.gz` (`.zip` for Windows).
- The release's first job also checks that `server.json` and every npm package carry the tag's version. CI packs every npm package and runs the launcher against the release build (`npm/pack-check.sh`): `--version`, an MCP `initialize`, and `install` from a global and an npx layout.

## 0.9.0 (2026-12-06)

**Upgrading:** nothing to re-install, no new hook event. Upgrade CoordinationHub to 1.6.0 (`coordinationhub seals`) and Sigillum to 0.3.0 (`sigillum ready --json`, `sigillum-mcp`); with older ones the new parts are skipped silently, and Sigillum shows as too old or not installed. A `~/.mem-harness/harness.json` of your own gets none of the new defaults by itself; copy these from `mem-harness print-config`:
- under `brief_sections`: the `hub_open_work` entry (the Open work line);
- under `backends`: the `sigillum` entry;
- under `routes`: the entry whose `tool` is `sigillum_verify`.

The write gate fix and the done-seal check need nothing from your config.

- **The write gate asks the file's own repository.** Found in live testing: a session started in repo A could write into repo B's superseded area, because the PreToolUse gate asked the hub about the session's project. The gate now resolves the project from the file: a relative path against the hook input's `cwd`, then the nearest existing folder of the path (resolved, so the file need not exist), then the nearest folder holding `.git` (a linked worktree is its own project). It sends that root, that project's hub store and the resolved path. When `MEM_HARNESS_PROJECT` is set, it decides the project only for files inside the folder it names; a file in no repository is checked against the session's project.
- **A done seal completes a builder's hand-back.** At SubagentStop a builder that edited files and handed back without a `Claims:` or `Untested:` line is not asked when `coordinationhub seals --json --owner <its name> --state done` lists a seal of its own made since it started (SubagentStart notes a builder's start time). A hub that is missing, older than 1.6.0 or broken leaves the check as it was, silently. The ask now also offers `hub_seal_put` with state `done` and `delivers`.
- **Open work in the brief.** New section parser `hub-open-work` and built-in section `hub_open_work` (`coordinationhub seals --json --state open --limit 6`, only with a hub store): `## Open work (CoordinationHub)` with "- Open work: N open (ref (owner), ...)", up to five, newest first; nothing when none is open.
- **Sigillum is a backend.** `sigillum-mcp` over stdio, readiness from `sigillum ready --json` (0.3.0), no store, no switch variable, tools exposed as `sigillum_hash`, `sigillum_verify`, `sigillum_canonicalise`, `sigillum_manifest` and `sigillum_verify_manifest`. It owns no feature. `harness_ask` routes "is this file or delivery unchanged since it was stamped" to `sigillum_verify` (also `sigillum_verify_manifest`, `sigillum_hash`). A missing binary is a backend that is not ready, as for the others.
- **Linked worktrees say where their ignores went.** In a linked worktree the tool-store block goes to the main repository's shared `info/exclude` (as before). The first time it is added there, the next session start's `## Setup` says once: "Added tool-store ignores to <common>/info/exclude, shared by every worktree of this repo."

## 0.8.0 (2026-12-06)

**Upgrading:** re-run `mem-harness install` and merge the new `PreToolUse` entry (matcher `Write|Edit|MultiEdit|NotebookEdit`, `mem-harness hook pre-tool`). Upgrade CoordinationHub to 1.5.0, Libellus to 1.6.0 and Relatum to 1.6.0 together (Sigillum stamps). A `~/.mem-harness/harness.json` of your own needs the new `hub_plan` entry from `print-config` under `brief_sections`. With an older hub everything below is skipped or allowed, and said once.

The harness's part of the Sigillum wiring (Sigillum `docs/WIRING.md`): ownership, stamps and plan state across CoordinationHub, Libellus and Relatum. The tools still work alone; this runs only inside the harness, and only with a `hub` backend configured.

- **The write gate.** A new PreToolUse hook asks `coordinationhub gate <path> --agent-id <agent> --json` (with the store the hub's server uses) before every `Write`, `Edit`, `MultiEdit` and `NotebookEdit`, and passes a deny through as `permissionDecision: deny` with the hub's reason: a file under a superseded plan area ("paused: do not resume; replaced by ...") or locked by another agent. Until now no PreToolUse hook was installed, so the hub's lock gate never fired. The agent is the harness name (`main`, or the sub-agent's `<type>-<id>` name). One process start per edit and nothing else; other tools do no work. A hub that is missing, older than 1.5.0, broken or slow (5 s) never blocks an edit: the edit is allowed and the session hears why once.
- **`main` is a root agent.** Session start registers `main` with the hub with no parent (beside the brief, about 7 ms), so the main session may set the plan. A refusal is a line under `## Setup`.
- **The registry feed.** After a successful `libellus_note`, `libellus_resolve`, `libellus_promote`, `relatum_new`, `relatum_edit`, `relatum_supersede` or `relatum_append`, every object in the reply with a `ref` and a `stamp` is sealed in the hub (`seal_put`), owned by the calling agent (the call's `agent`, `agent_id` or `author` when it is an agent name, else `main`). It runs after the reply is sent and never changes it; refusals and failures are counted in `harness_status` under `seal_feed` and logged once per distinct text.
- **The plan in the brief.** A `## Plan (CoordinationHub)` section from `coordinationhub plan --json`: objective, next step, superseded areas with what replaced them, and the plan stamp, when there is any of the first three. Sub-agent briefs add one pre-flight line: restate the objective and the superseded areas you must not touch, and stop and re-read when `hub_plan_get`'s plan stamp differs. New section parser `hub-plan`.
- The PreToolUse hook takes about 25 ms per edit on macOS (release build, 20 runs, the whole `mem-harness hook pre-tool` including the hub's start); other tools never reach it (the matcher) and do no work if they do.
- A new clippy lint (`cloned_ref_to_slice_refs`) in two `memory.rs` tests is fixed.
- Not in this release: the hand-back check accepting a `done` seal, and "Open work" from `seal_ls` in `harness_brief`. The hub has seal tools only over MCP, which the hooks and the native brief tool cannot reach.

## 0.7.1 (2026-12-04)

**Upgrading:** nothing to merge, no new hook event. One new setting, `brief.save_paths`.

The stop check's decision nudge fired on the wrong turns (field report, section 13): on "Nothing has been decided yet", on a summary reporting a decision already saved and committed, and on an explanation of the check that quoted its words. Each false block cost a full extra request and showed as "Stop hook blocking error".

- **A stated decision no longer blocks the stop.** When the main agent's last message states a decision and the turn saved and committed nothing, the next prompt carries a one-line note (UserPromptSubmit context), said once, in that session only. It costs no request, and a wrong guess costs a line. Blocking stays for what it was made for: a change to configuration, rules or agent definitions with nothing saved, and any edit under `nudge_when: "edits"`. A sub-agent's decision is left to its hand-back.
- **More saves are seen.** An edit to a file matching the new `brief.save_paths` (Claude Code's memory folder `*/.claude/projects/*/memory/*`, `HANDOFF.md`, `ROADMAP.md`, `DESIGN.md`, `docs/design/`, `docs/decisions/`, `docs/adr/`) and a shell command that names the memory folder count as saves; a `git commit` in the turn counts as recorded.
- **Claude Code's own files are not rules changes.** `*/.claude/*` in `nudge_paths` matched the whole path of `~/.claude/projects/.../memory/*.md`, so saving to Claude Code's memory beside a project edit could itself be reported as a rules change. Files outside the project and `save_paths` files are now never rules changes.
- **The decision test reads the sentence.** A match does not count inside quotes or back-quotes, in a question, within six words after a negation, condition or contrast ("nothing has been decided", "if the turn settled a decision", "the opposite of a decision", "can't"), or in a sentence that reports it kept ("already saved", "committed"). A message that quotes one of `brief.decision_words` is talking about the words and does not count. The three messages from the report are tests.
- **The note names where each kind belongs:** a decision about the project goes to its own records or Claude Code's memory; a rule for every agent to `relatum_new`; your own decisions and dead ends to `libellus_note`; a result to `adsertio_claim` (only stores that exist are named).

## 0.7.0 (2026-11-29)

**Upgrading:** nothing to merge, no new hook event.

- **Quiet sub-agents are named to the lead.** In the field two sub-agents sat stuck for eight hours between them (one waiting for a notification that could not come, one on a bare `wait`), and the lead saw nothing: an agent that never stops to wait is invisible until it is done. Each sub-agent tool call is now its heartbeat (a small file written by the PostToolUse hook; SubagentStart writes the first, SubagentStop removes it). At the main agent's tool calls, prompts and stops, checked at most every 3 minutes, a sub-agent of the session with no tool call for `brief.quiet_minutes` (30; 0 turns it off) is named once, most quiet first: its name, type, agent id and how long. The header says a single long tool call looks the same (a 25-minute build makes no call until it returns), so the lead checks before acting. At three times the figure it is said once more, plainly. A call ends the quiet spell; a later one is told anew. At Stop the news keeps the agent going once, as ended jobs do. A resumed sub-agent with no new SubagentStart is picked up by its next call; a restart (session start with `startup` or `resume`) drops the old process's agents; another session's agents are never named. The hub heartbeat is not sent from the hook (38 ms of process start per tool call, and it would register every sub-agent in the hub).
- **One hint at the first edit.** The routes table is shown at session start, hours before the moment it helps. After an agent's first edit-tool call of a session (`brief.edit_tools`) it is told once: which tests to run for the change (`chisel_diff_impact`), who breaks if the file or symbol changes (`wikifier_get_dependents`, `stele_impact_radius`), and whether a test would notice a wrong line (`probatio_mutate_diff` with `estimate: true`). Only tools that are on are named; with none of those backends configured nothing is said. Only the main agent and sub-agents with the general card get it (role cards already carry these moments). Off with `brief.first_edit_hint: false`. The text is the `first-edit` template in your own config, else the built-in one; a project file cannot set it.
- The post-tool hook stays at about 6 ms median on Windows (5.8 ms before, 5.8 to 6.1 ms after: 20 runs each, release build, a 3 MB record).

## 0.6.1 (2026-11-29)

- The context figures say something different to the main session. 0.6.0 told every agent past 350,000 tokens to "write your hand-off and hand back, whatever state the work is in". That is right for a sub-agent, which has a lead to hand back to. The main session has no one to hand back to, and being told to stop would drop the user's work. It is now told to keep the work going, save decisions and state as notes, give long reading and long runs to sub-agents, and tell the user that a compact or a fresh session is due. Sub-agents are told what they were told before.

## 0.6.0 (2026-11-29)

**Upgrading.** Re-run `mem-harness install` and merge the hooks it prints: it now wires a `PostToolUse` hook (`mem-harness hook post-tool`). Upgrade the tools to the versions that answer `ready --json` and the new forms: Stele 2.6.0, Wikifier 5.7.0, Chisel 0.26.0, Trammel 4.6.0, Probatio 0.10.0, CoordinationHub 1.4.0, Relatum 1.5.0, Adsertio 1.6.0, Libellus 1.5.0. Older tools still work; the brief says "too old to report readiness", and an older Libellus is not fed spend (`doctor` says so). The stop check now asks only about configuration, rules and decisions; set `brief.nudge_when: "edits"` for the 0.5 rule.

The hooks and the brief:

- **The brief says which backends can answer.** Session start runs the readiness check beside the brief's sections: one `ready:` line for the ready ones, one line for each that is not (state, summary, the call that fixes it), one line for tools too old to answer. A store the first write makes is no longer sent to `harness_init`. The check is saved for sub-agent briefs and `harness_brief` (6 hours).
- **Where working files go.** The Setup section says: working files go in `.swarmwork/`, never in `.swarmnotes/`; and that hub locks matter only when several agents share one working tree.
- **Relatum's damage has a cause.** The native reader follows Relatum 1.5's store format: `.relatumignore` patterns and `.not-notes` folders are skipped, `title` stands in for a missing `summary`, and a `log` is not a rule (the brief names a log and its newest heading). The damaged-notes line gives causes by class with counts, the folders that hold most, and what to do ("642 files have no header: list their folders in .relatumignore").
- **Finished jobs and last session's use reach the agent.** Session start prints the jobs that ended (failed first) and "Last session's calls: 0 calls: probatio, adsertio; stele 41". The main agent's next prompt, tool call (`PostToolUse`) or Stop says the same, once, even with two sessions in one project; Stop keeps the agent going once to hear it.
- **Context figures, enforced by the harness.** After each tool call every agent, sub-agents included, is told once when its context (input + cache read + cache write tokens of its latest request, from the end of its own session record) passes `templates.plan_tokens` (300,000) and again at `templates.handback_tokens` (350,000). It reads at most 256 KB and starts no command (7.6 ms median on Windows). Off with `brief.context_check: false`.
- **Spend is fed.** At Stop and SubagentStop the requests written since the last feed go to `libellus spend --stdin`, one line each with the agent's name, model, token counts, context and the request id as key; only where the project's Libellus store exists. Off with `brief.feed_spend: false`.
- **Role cards.** SubagentStart gives the card for the agent's role (builder, reviewer, finisher, checker) chosen by `templates.roles` (agent type -> card), then by words in the type, else a short general card; each states the context figures. Template filling moved to mh-core, shared with `harness_template`.
- **A sharper stop check.** It asks to save after a turn that edited a file matching `brief.nudge_paths` (`.claude/`, `AGENTS.md`, `CLAUDE.md`, `.mem-harness/`, `.swarmnotes/`, CI workflows, ...) or whose last message states a decision (a whole-word match of `brief.decision_words`); plain code edits stay quiet. At SubagentStop a builder that edited files and handed back with neither a `Claims:` nor an `Untested:` line is asked once for them (`brief.ask_handback`). The report's "nudge arrived twice" is the host showing one block twice (the session record holds one hook run, written as both feedback and a blocking-error attachment); the harness emits it once.
- **Protected files.** `brief.protected` (path patterns; a project file may set it) is listed in the brief as files a lead must never brief an edit to.
- `doctor` no longer calls `.swarmwork`, `.probatio` or `.wikifier_staging` an old store. Wikifier keeps its map in the project and builds it on first use, so the advice to delete that folder was wrong.
- A tool's version is read from its `--version` JSON `version` field when it prints JSON (Trammel 4.6.0 was read as its `schema_version` 4.0.0 and called too old); a never-built or empty index that builds on its first call reads "builds on first use".
- Templates: the hand-back and review texts name `hub_hand_back` and `adsertio_view tag=<lane>`; the route "hand back so it survives a restart" is `hub_hand_back`.

From the field report on Specula (`HARNESS_LOG_REPORT.md`). The MCP server, its native tools and the config:

- **Readiness, not liveness.** `harness_status` now says per backend whether it can answer for this project: `ready`, `state`, `summary` and the `fix` to call, from each tool's `<cli> ready --json` (new `backends[].ready` setting), run at once, in the project, with the server's environment. A tool too old for `ready` is `unknown: upgrade <tool> to <version> or later`; it is asked `--version` first and never sent `ready` (Trammel 4.5.1 runs `ready` as a plan goal). `mem-harness doctor` shows the same.
- **Tools learn they run behind the harness.** Every server and command gets `MEM_HARNESS=1` and `MEM_HARNESS_TOOL_PREFIX`, so a tool can name its tools as the agent sees them and leave out standalone advice.
- **A reviewer's allow-list.** `harness_status` lists `read_only_tools` (tools marked `readOnlyHint: true`) and the `allow_list` line to paste into an agent definition; `mem-harness read-only-tools` prints it. Backends without annotations are named with the version to get.
- **Evidence still resolves.** Every server, Adsertio's included, gets every backend's store variable, so `trammel:` and `chisel:` evidence finds the stores kept outside the project. `git_exclude` adds `.probatio` and `.swarmwork`.
- **A finished job reaches the agent.** A reply with a `job_id` still queued or running is waited on by the harness through the backend's `job_status`; when the job ends, one record goes into the project's inbox (`_harness/inbox`), failed and lost jobs marked. A job the agent read or cancelled itself is not announced; a backend exit or the session's end records its jobs as lost.
- **Use is counted.** Calls per backend and per tool, saved per session in `_harness/usage`, so the next brief can say which tools went unused. Counts are per session: MCP does not say which agent called.
- **New tools.** `harness_ask` (which tool answers this question, schema included), `harness_template` (role cards for builder, reviewer, finisher and checker, a hand-back, a review brief and the lead's loop, with this session's tool names; text from the user's config only), `harness_lint_brief` (how much reading a brief asks for, as bytes / 4).
- **Routes in the agents' words.** "seeded faults", "does a test hold this fix", "take nothing on its word", "who breaks if I change this file", "what is waiting, running, blocked", "check the commit before a push", "hand back so it survives a restart", "which agent has gone quiet"; `routes[].also` and `routes[].phrases`. The instructions say when the hub's locks apply.
- **Set-up on first use.** `harness_init`'s text says the stores are made by their first write; a store tool that still fails for want of its store gets the line naming `harness_init`.
- Proxy tests wait up to 30 s (a loaded machine needed more than 10 s for the 64 MB line test).

## 0.5.2

macOS test fixes. No change to the harness itself.

- `a_hung_server_behind_a_wrapper_is_stopped_at_the_handshake_timeout` gave the handshake 500 ms. When the shell wrapper was slow to start the fake server, the harness stopped it before the fake had logged its pid, and the test failed (2 runs in 7 on a Mac). The limit is now 2 s.
- `drop_stops_a_server_behind_a_wrapper` gave the server 200 ms between closing its stdin and the kill. Under load the fake behind the wrapper was sometimes killed before it logged the EOF, and the EOF check failed. The grace is now 1 s. In both tests the server was stopped correctly; only the check came too early.

## 0.5.1

Windows test coverage. No change to the harness itself.

- The process and pipe edge-case tests (`pipes.rs`, `groups.rs`, `threads.rs` in `mh-backend`) ran only on Unix. They now run on Windows too: each test names its `/bin/sh` server and the same steps for a new `mh-fake-mcp script` mode, and the test body is shared. On Windows they exercise the job object that stands in for a process group: shutdown behind a wrapper, an exit stopping what the server started, `keep_children`, a grandchild holding stdout or stderr, a stalled writer, the backlog limit, thread leaks and idle CPU. The Unix servers are unchanged.
- Two `mh-proxy` tests read a backend's status before its failing first start had finished and failed about one run in five on Windows under a parallel load. They now wait for the `failed` state (`harness_status` does not wait for a start, by design).

## 0.5.0

**Backend stores no longer go in the repository.** Opening a repository used to leave `.stele-context`, `.chisel`, `.coordinationhub` and, after a Trammel call, `.trammel` in it, untracked and easy to commit. Now the harness points each of those tools at a folder outside the project, using the setting the tool already reads:

- stele's index (rebuildable, and large on big repositories) goes to the OS cache folder: `~/Library/Caches/mem-harness`, `~/.cache/mem-harness` or `%LOCALAPPDATA%\mem-harness\cache`.
- chisel (test results and issues), trammel (plans) and coordinationhub (locks and messages) go to `~/.mem-harness/projects`.
- One folder per project under each, named after the project and a hash of its path, with a `project.json`. `MEM_HARNESS_DATA_DIR` and `MEM_HARNESS_CACHE_DIR` move them.
- New backend setting `storage` (`kind`: `cache` or `data`; `env` or `arg`), so a third-party server can be given a store folder the same way.
- The brief's commands get the same folders, and the chisel issues section now checks chisel's store there (`only_if_store`).
- `mem-harness env` prints the variables for a shell. `mem-harness projects` lists every project's stores, and `projects move` and `projects forget` carry them over after a rename or delete them. `doctor` shows where each store lives and warns about store folders left in the project.
- Safety net: the store folder names (new top-level `git_exclude`, user config only) are kept in a marked block in the repository's `.git/info/exclude`, which is never committed. The opt-in memory stores (`.swarmnotes`, `.libellus`, `.adsertio`) are in it too. They stay in the project as before.

**Upgrading:** each tool starts its store afresh in the new place; existing store folders in your projects are left alone, and `doctor` lists them so you can delete them. Chisel's results and issues and Trammel's plans from before are not carried over: to keep them, copy the old folder's contents into the folder `doctor` shows.

## 0.4.2

Fixes from a review of the 0.4.0 and 0.4.1 changes and from a stress run on real repositories (linux, llvm-project, rust and about 30 smaller sample projects). Each review fix has a test that fails without it, except the Linux-only one. Also a bench re-run on 0.4.1 ([bench/](bench/README.md)).

**Hooks**
- The stop check no longer asks to save after a turn whose only change is a `git pull`, `checkout` or `reset` to commits made earlier. `HEAD` moving now counts as an edit only when the turn made a commit. A snapshot saved by 0.4.x is not read as a baseline, so the first stop after upgrading falls back to the edit tools in the transcript.
- The stop check reads transcript lines written with spaces after the colons (`"type": "user"`).
- PostCompact still saves at most 20 "not yet recorded" items, but now reports how many more it left out.
- A third-party line made only of `-`, `=`, `*` or `_` is bracketed in the brief (`[---]`): under a line of text it made that text a Markdown heading.
- Linux: a hook timeout takes all its process facts from one `ps` snapshot, so a process that a still-running command starts at that moment is no longer taken for an orphan and killed. Before the KILL that follows TERM, each pid is checked again: still there under the same parent, or re-parented to init or to us. A pid that exited and was reused is not sent KILL.

**Backends**
- One call larger than 32 MiB to a server busy with another call no longer gets the server stopped as "not reading its stdin" at the next message: the line being written is not counted as backlog.
- A malformed request from a server (its line has a `"method"`) no longer fails our pending call that has the same id; servers number their own requests. A malformed reply still fails its call at once.

**Proxy**
- A call that starts a failed backend itself now does so on its own thread, so a cancel ends the call at once instead of after the backend's whole handshake limit.
- A request longer than the 64 MiB line limit is answered with its own id (read from the line's start), not `null`, so the client stops waiting.
- A call cut short because the harness is shutting down says so, instead of advising to install the backend.

## 0.4.1

Windows compatibility fixes from an adversarial review on Windows 11. Each one was reproduced there except the `env_pass` additions and the `USERPROFILE` order. macOS and Linux behave as before, apart from the JSON and Relatum changes, which apply everywhere.

**Processes (Windows)**
- Backend servers and hook commands are put in a job object as soon as they start, and the job is ended where Unix stops the process group. Before, only the direct child was killed, so a server behind `npx`, `uvx` or a `.cmd` shim kept running after shutdown, a crash restart or a handshake timeout, and a hung one never exited. The README and the 0.4.0 notes said otherwise.
- The MCP server and the hooks no longer hand their own stdin, stdout and stderr to every process they start. A process a hook command left running used to hold Claude Code's pipe open, so the hook looked hung until that process exited (10 s past the timeout in the repro).
- Tests that check this now run on Windows too: servers behind a `.cmd` wrapper are stopped at shutdown and at a handshake timeout, and a timed-out hook command's background process is stopped with it.

**Files and paths (Windows)**
- A `harness.json` that starts with a byte order mark (Notepad, `Set-Content -Encoding utf8`) loads. Before, every hook went silent and `mcp` refused to start. A UTF-16 file (Windows PowerShell 5.1's `>`) gets an error saying to save it as UTF-8.
- The project root is shown as `C:\repo`, not `\\?\C:\repo`. The model built paths from the old form, and CoordinationHub took a lock on `\\?\C:\repo\a.txt` to be a different file from `a.txt`.
- `~` is `%USERPROFILE%` (where cargo and PowerShell look) before `HOME`.
- The stop check's snapshot is saved even when a virus scanner holds the old file for a moment: a busy rename is retried for up to 1 s. Before, the save failed silently, and the next stop asked again about changes that had already been asked about.
- Command lookup skips a file with no extension (such as a Git Bash shell script), which Windows cannot start (os error 193).
- `env_pass` keeps more of the Windows basics: `HOMEDRIVE`, `HOMEPATH`, `USERNAME`, `USERDOMAIN`, `COMPUTERNAME`, `OS`, `PROCESSOR_ARCHITECTURE`, `NUMBER_OF_PROCESSORS`, `ProgramFiles(x86)`, `ProgramW6432`, `CommonProgramFiles` (and its `(x86)` form), `ALLUSERSPROFILE` and `PUBLIC`.

**JSON-RPC (all platforms)**
- A lone UTF-16 surrogate escape (`"\ud83d"`, which `JSON.stringify` writes for a string cut inside an emoji) is read as U+FFFD. Before, the whole message was refused. A backend reply refused that way was dropped, and its call waited out `call_s` (1 hour by default).
- A backend reply that does not parse fails its call at once, with -32700.
- A client request that does not parse (for example, nested over 256 levels) is answered with its own id, not `null`, so the client is not left waiting.
- A byte order mark before a message is skipped (PowerShell pipes add one).

**Relatum**
- One sub-folder of `.swarmnotes` that cannot be read is reported as damaged. Before, it hid every rule from the brief.

## 0.4.0

Fixes from a second adversarial review (30 confirmed, 15 plausible findings), and the known limits, except Windows-specific work.

**Security**
- A project's `.mem-harness/harness.json` may now set only `profile` (one of yours), `brief` and `main_agent`. `profiles`, `ownership` and `routes` moved to your own config, because a repository could otherwise:
  - hide a feature's owner by replacing the ownership table or defining its own trims;
  - put its own text into the instructions the model reads.
- A trim is one name (`[A-Za-z0-9_-]`). A comma or a NUL character used to get past the owner and `core` checks.
- Each ownership entry lists the owner's protected groups and tools (`protect`). Before, the check only worked when a feature's name equalled a group name.
- Unknown keys are errors inside every object, not only at the top level, so a typo cannot silently turn off `env_pass`.
- `MEM_HARNESS_CONFIG` must be an absolute path. A relative one would have been read from the repository.
- Command lookup skips files without an execute bit, as the shell does.
- Command lookup ignores relative and empty `PATH` entries (since 0.3.0), so a program is never found through the folder the harness was started in.
- `Value::obj` with a repeated key keeps one entry, as parsing does.
- `print-config` and the usage text point at `~/.mem-harness/harness.json` and list `MEM_HARNESS_PROFILE`.

**Backends** (Unix; Windows is unchanged)
- Each server runs in its own process group, which is stopped (TERM, then KILL) when its connection ends. A server started through `sh -c` or `npx` no longer survives shutdown, and a process it leaves holding the pipes no longer leaks two threads per restart. Set `keep_children` to opt out.
- A connection that ends late no longer overwrites a newer connection's status.
- Cancelling a call is honoured while its server is still starting.
- A large reply that arrives just before the server exits is no longer lost.
- `initialize` is never cancelled (the spec forbids it).
- Memory and CPU:
  - the read buffer shrinks after a huge line;
  - ping replies are dropped while the write backlog is large;
  - a server that stops reading stdin is stopped once 32 MiB is waiting;
  - an idle server costs far less polling: 9 idle backends now use about 0.3% of a core.

**Proxy**
- Calls waiting on a backend that failed to start share one start and one 60 s deadline, instead of starting it once each.
- A call is no longer answered "unknown tool" when another fetch replaced its own.
- A cancelled call stops waiting at once.
- `logging` is declared, `logging/setLevel` works, and relayed log messages below the set level are dropped.
- Shutdown takes at most about 3 s, down from about 6 s.
- A message of exactly the 64 MiB cap is accepted.
- A duplicate in-flight request id gets -32600.
- Refetches after tools/list_changed are coalesced.
- The retry timer no longer loses a backend after a thread-spawn failure.

**Hooks**
- New hook event `prompt-submit` (UserPromptSubmit; `mem-harness install` wires it). It prints `{}` and records where the working tree stands, so the stop check sees edits made with shell commands too. Re-run `mem-harness install` and merge the new `UserPromptSubmit` entry.
- The stop check, in a git repository: the turn edited files when the tree changed since the turn began (git `HEAD`, `git status` and each listed file's size and time) and the turn ran an edit or shell tool. Edits you make in your editor while the agent only reads are not blamed on it. Outside git it still goes by the edit tools in the transcript.
- The stop nudge is asked once per set of changes. It used to repeat on every later turn started by a background task or a sub-agent's hand-back, for edits it had already asked about.
- The stop check lets the agent stop when the last prompt is older than the part of the transcript it reads, instead of judging a turn it cannot see.
- PostCompact retries line by line only when Libellus refused the batch, not after a timeout, and the whole hook stops after 30 seconds, reporting what it did not save. A hanging Libellus used to keep it waiting about 220 seconds.
- PostCompact reads earlier notes page by page, so the duplicate check works in a store of any size (it was skipped once the listing passed 4 MB), and makes at most 40 `libellus get` calls. When the check cannot finish, the lines are saved anyway and the report says so.
- Lines in the "Not yet recorded" list that end in a colon, and bold sub-headings in it, no longer end the list. A line starting with a note kind and a colon is always an item.
- A text section's output and Chisel's issue lines can no longer start a heading in the brief (`## x` is shown as `[##] x`); control characters are dropped. Libellus, Relatum and Adsertio output is unchanged.
- A symlinked `.swarmnotes`, which Relatum uses, is no longer called refused. Each tool's own rule applies: Libellus refuses a symlink or file, Adsertio walks past one, Relatum follows a symlink. The brief's rules and its Setup section use the same lookup.
- The trim marker names the section's `tool` (`chisel_issues`, not `issues`).
- A section with a small weight keeps its heading and trim marker instead of vanishing when space is short.
- Hook command timeouts signal through `mh-sys`, so they no longer need a `kill` binary. A process that left the command's group (`setsid`) is found before the kill and stopped too; on Linux the hook process is a subreaper, so one that double-forked out is found as well.

## 0.3.0

Fixes from a full adversarial review (32 findings, 28 reproduced with failing tests), and room for new tools.

**Security**
- A project's `.mem-harness/harness.json` can no longer name commands. It is now an overlay limited to `profile`, `profiles`, `brief`, `main_agent`, `routes` and `ownership`. `backends`, `stores` and `brief_sections` come only from `$MEM_HARNESS_CONFIG` or `~/.mem-harness/harness.json`. **If you kept a full config in a project, move it to `~/.mem-harness/harness.json`.**
- `env_pass` gives a backend only the basic system variables plus the ones listed, not your whole environment.
- `install` quotes the binary path for sh and PowerShell.
- The release workflow checks the tag against the version, runs the tests, and only the publishing job may write.

**Reliability**
- **Backends:**
  - one writer thread per server, so a stalled pipe can no longer block calls past their time limit or hang shutdown;
  - an exit is noticed even while a child the server started holds its output;
  - no "broken pipe" errors in the moment after a server exits;
  - output lines are capped;
  - a server that hangs at startup now counts toward the restart guard.
- **Proxy:**
  - a backend that failed to start is retried (on a call, on `tools/list` and on a backoff), and `list_changed` is sent when its tools appear;
  - a backend panic answers the call with an error;
  - a backend still starting when the harness exits is stopped once its start finishes;
  - a request with an id but no method gets -32600, and a bad cursor gets -32602;
  - an unknown protocol version gets the newest one; 2025-03-26 is dropped;
  - stdin lines are capped.
- **Hooks:**
  - command timeouts hold even when a command leaves a process behind (on Unix the process group gets TERM, then KILL);
  - `MEM_HARNESS_PROFILE` typos are reported instead of crashing;
  - a hook never exits non-zero.
- **Memory hooks:**
  - unsaved items are cleaned of control characters, and retried one by one if the batch is refused;
  - items saved by an earlier compact are skipped;
  - the "Not yet recorded" list is found under any heading level, as a numbered or bold label, and outside code blocks;
  - task notifications, system reminders and other injected entries no longer count as a new prompt in the stop check;
  - the nudge names only the save tools whose store exists;
  - a symlinked store is reported, not used.

**Correctness**
- Config validation: a trim must reach a backend that has a `disable_env` and must never hide a feature from its owner. `main_agent`, env keys and `disable_env` are checked. Numbers out of range are errors, not silently replaced. Unknown keys are errors.
- JSON: a repeated key keeps one entry with the last value, and `\u` takes exactly four hex digits.
- The project root is canonical, and `MEM_HARNESS_PROJECT` is checked. Relative commands are resolved against the project. Windows tries `PATHEXT`.

**Adding tools without code**
- Per backend: `handshake_s`, `call_s`, `env_pass`, and `hide_tools` / `only_tools`. The proxy enforces hiding itself, so it works for third-party servers.
- `brief_sections` (with a generic `text` reader), `stores` (with `save_hint`, used by the stop nudge), and `save_tools` / `edit_tools` are config. A new backend kind needs a `KNOWN_KINDS` entry and one match arm, and reads its own settings from `BackendSpec::raw`.

## 0.2.1

- **Fix:** when a backend crashes, its status now records the exit before the waiting calls are failed. Previously a caller could see the crash error and then read a status that showed no error yet. This also made one backend test fail about once in 600 runs, and once on main CI.
- README: "Roll back" now says the backups come from the commands `mem-harness install` prints.
- The `mem-harness` crate now uses the workspace `description`.

## 0.2.0

**Memory that was never saved**
- **PreCompact:** the compact summary is asked to end with a `## Not yet recorded` list, one line for each decision, dead end, question or result that was not saved.
- **PostCompact:** those lines are saved as Libellus notes for `main`, tagged `from-compact`, so they reach later sessions too. Turn it off with `brief.save_unrecorded_on_compact`.
- **Stop and SubagentStop:** a turn that edited files but called no save tool is asked, once, to save before it stops. Turn it off with `brief.nudge_on_stop`. A project with no stores is never asked.

**Install and docs**
- `mem-harness install` now prints setup for every project: a backup step, `claude mcp add --scope user`, and all six hooks. Previously it printed project setup that did not match the README.
- The README no longer hardcodes `/Users/...` paths. Roll back now restores the backups that `install` tells you to make.
- `bench/` holds the comparison runs, scripts and results behind the release-note numbers. Corrected figure: first-turn context fell by 8%, not 17%. The 17% was newly cached tokens.

**Fixes**
- The brief's claims heading is now "Claims unverified or refuted", because it lists both.
- `doctor` checks the `relatum` CLI, which `init` needs.
- Removed unused crate dependencies. A test now fails on any dependency that no code uses.

**CI and releases**
- CI runs fmt, clippy, tests and a release build on Linux, macOS and Windows.
- Release binaries for 4 targets, with `SHA256SUMS`.

## 0.1.0

First release: one MCP server and one set of hooks in front of the nine tools, an ownership table, a merged brief, and the `harness_status`, `harness_brief` and `harness_init` tools.
