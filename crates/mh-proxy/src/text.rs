//! Text the proxy writes for the model: the `initialize` instructions, the
//! `harness_status` tool definition, and the messages for failed calls.

use mh_core::Config;
use mh_json::Value;

/// The most `instructions` may hold; Claude Code and AGY show it in every session.
pub const INSTRUCTIONS_MAX: usize = 3600;

/// The `instructions` of the `initialize` reply: who owns each feature,
/// which tool answers which question, and the rule to re-read claims and
/// rules after compaction. Never longer than [`INSTRUCTIONS_MAX`] bytes:
/// route lines that do not fit are dropped and the last line says so.
pub fn instructions(cfg: &Config) -> String {
    instructions_for_host(
        cfg,
        &mh_core::HostProfile::for_host(mh_core::HostKind::Claude, false),
    )
}

/// Host-aware [`instructions`]: on AGY (`HostKind::Agy`), `harness_call` is
/// always registered so muted tools remain reachable even without `listed_tools`.
pub fn instructions_for_host(cfg: &Config, host: &mh_core::HostProfile) -> String {
    // With a short list (`listed_tools`) or AGY host muting, mention `harness_call`.
    let has_call = cfg.listed_tools.is_some() || host.kind == mh_core::HostKind::Agy;
    let ask = if has_call {
        "Unsure which tool, or it is not listed? harness_ask(question) names it, schema included; \
         harness_call {tool, arguments} runs one not listed."
    } else {
        "Unsure which tool? harness_ask(question) names it, schema included."
    };
    let head = format!(
        "Mem-Harness fronts {} tool servers as one; tool names are <backend>_<tool>. \
         harness_status says per backend whether it can answer for this project, and the fix if not. \
         {ask}",
        cfg.backends.len()
    );
    let mut tail_lines: Vec<&str> = Vec::new();
    if cfg.backend("hub").is_some() {
        tail_lines.push(
            "Hub locks matter only when several agents share one working tree; with a worktree each, skip them.",
        );
    }
    if !cfg.stores.is_empty() {
        tail_lines.push(
            "Note, board and claim stores are made by their first write (older tools: call harness_init).",
        );
    }
    tail_lines.push(
        "After compaction, re-read claims and rules with their tools; never rely on remembered ones.",
    );
    let tail = tail_lines.join("\n");
    let tail = tail.as_str();
    let mut lines = vec![head];
    if !cfg.ownership.is_empty() {
        lines.push("Owner of each feature (use only the owner's tools for it):".to_string());
        for o in &cfg.ownership {
            lines.push(format!("{}: {}", o.feature, o.owner));
        }
    }
    // Routes to listed tools first; those the short list hides come under
    // a line of their own that says how to reach them (dropped first when
    // the text is too long).
    // A route to a harness tool (the freshness question -> harness_status)
    // is said by the first line already; harness_ask still has it.
    let route = |r: &&mh_core::Route| format!("{} -> {}", r.question, r.tool);
    let (shown, hidden): (Vec<&mh_core::Route>, Vec<&mh_core::Route>) = cfg
        .routes
        .iter()
        .filter(|r| !r.tool.starts_with("harness_"))
        .partition(|r| cfg.in_tool_list(&r.tool));
    let mut routes: Vec<String> = shown.iter().map(route).collect();
    if !hidden.is_empty() {
        routes.push(HIDDEN_ROUTES.to_string());
        routes.extend(hidden.iter().map(route));
    }
    if !routes.is_empty() {
        routes.insert(0, "Which tool answers which question:".to_string());
    }
    let join = |lines: &[String], routes: &[String], more: bool| {
        let mut all: Vec<&str> = lines.iter().map(String::as_str).collect();
        all.extend(routes.iter().map(String::as_str));
        if more {
            all.push("(more routes are in harness.json)");
        }
        all.push(tail);
        all.join("\n")
    };
    let mut text = join(&lines, &routes, false);
    while text.len() > INSTRUCTIONS_MAX && routes.len() > 1 {
        routes.pop();
        // The heading of the hidden routes never ends the list.
        if routes.last().map(String::as_str) == Some(HIDDEN_ROUTES) {
            routes.pop();
        }
        text = join(&lines, &routes, true);
    }
    while text.len() > INSTRUCTIONS_MAX && lines.len() > 1 {
        lines.pop();
        text = join(&lines, &[], true);
    }
    if text.len() > INSTRUCTIONS_MAX {
        let mut cut = INSTRUCTIONS_MAX;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text
}

/// The line before routes whose tool the short list (`listed_tools`)
/// hides.
pub const HIDDEN_ROUTES: &str = "Not in your tool list; run these through harness_call:";

pub const STATUS_TOOL: &str = "harness_status";

pub fn status_def() -> Value {
    Value::obj(vec![
        ("name", Value::str(STATUS_TOOL)),
        (
            "description",
            Value::str(
                "Compact (<2 KB) project health summary across backends (5-state UNINDEXED|INDEXING|READY_EMPTY|READY|ERROR \
                 + NOT_INSTALLED), gate blockers, active jobs, spec-lock status, and failure count. \
                 Params: verbose? (bool, default false; true returns full backends, allow_list, ownership, failures, tool_ledger), \
                 project_root? (string), host? (agy|claude|generic).",
            ),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                (
                    "properties",
                    Value::obj(vec![
                        (
                            "verbose",
                            Value::obj(vec![
                                ("type", Value::str("boolean")),
                                ("description", Value::str("Return full diagnostic payload (default false, <2 KB compact).")),
                            ]),
                        ),
                        (
                            "project_root",
                            Value::obj(vec![
                                ("type", Value::str("string")),
                                ("description", Value::str("Target git repository/worktree root (refuses $HOME, system dirs, and external non-git dirs).")),
                            ]),
                        ),
                        (
                            "host",
                            Value::obj(vec![
                                ("type", Value::str("string")),
                                ("description", Value::str("Optional host profile override: agy | claude | generic.")),
                            ]),
                        ),
                    ]),
                ),
            ]),
        ),
        ("annotations", read_only()),
    ])
}

fn read_only() -> Value {
    Value::obj(vec![("readOnlyHint", Value::Bool(true))])
}

fn one_string(name: &str, desc: &str) -> Value {
    Value::obj(vec![
        ("type", Value::str("object")),
        (
            "properties",
            Value::obj(vec![(
                name,
                Value::obj(vec![
                    ("type", Value::str("string")),
                    ("description", Value::str(desc)),
                ]),
            )]),
        ),
        ("required", Value::Array(vec![Value::str(name)])),
        ("additionalProperties", Value::Bool(false)),
    ])
}

pub const ASK_TOOL: &str = "harness_ask";
pub const CALL_TOOL: &str = "harness_call";
pub const TEMPLATE_TOOL: &str = "harness_template";
pub const LINT_TOOL: &str = "harness_lint_brief";

pub fn ask_def() -> Value {
    Value::obj(vec![
        ("name", Value::str(ASK_TOOL)),
        (
            "description",
            Value::str(
                "Which tool answers this? Give the question in your own words (\"would a test fail if this line \
                 were wrong\", \"who breaks if I change this file\"); get up to three tools to call, each with its \
                 input schema, so you can call it at once.",
            ),
        ),
        ("inputSchema", one_string("question", "What you want to know or do.")),
        ("annotations", read_only()),
    ])
}

/// `harness_call`, listed with a short list (`listed_tools`) or under `--host agy`.
/// Not read-only: it reaches every tool that is on.
pub fn call_def() -> Value {
    Value::obj(vec![
        ("name", Value::str(CALL_TOOL)),
        (
            "description",
            Value::str(
                "Run a tool that is on but not listed here (short list or host profile muting). Same arguments, \
                 reply and errors as calling the tool itself. harness_ask gives a tool's input schema.",
            ),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                (
                    "properties",
                    Value::obj(vec![
                        (
                            "tool",
                            Value::obj(vec![
                                ("type", Value::str("string")),
                                ("description", Value::str("The tool's name, for example stele_search.")),
                            ]),
                        ),
                        (
                            "arguments",
                            Value::obj(vec![
                                ("type", Value::str("object")),
                                ("description", Value::str("The tool's own arguments, as its inputSchema says.")),
                            ]),
                        ),
                    ]),
                ),
                ("required", Value::Array(vec![Value::str("tool")])),
                ("additionalProperties", Value::Bool(false)),
            ]),
        ),
    ])
}

/// The answer to a `harness_call` whose own arguments are wrong.
pub fn bad_call(why: &str) -> String {
    format!("{CALL_TOOL}: {why}. Fix: call {CALL_TOOL} with {{\"tool\": \"<name>\", \"arguments\": {{...}}}}; harness_ask gives the tool's schema.")
}

pub fn template_def(kinds: &[&str]) -> Value {
    Value::obj(vec![
        ("name", Value::str(TEMPLATE_TOOL)),
        (
            "description",
            Value::str(format!(
                "Ready text with this session's tool names: role cards (coordinator, scout, analyst, \
                 debugger, builder, runner, critic, steward), 3-Lens Verification Council templates \
                 (verify_tracer, verify_breaker, verify_simplifier), scout_brief, and additional cards \
                 (reviewer, finisher, checker, handback, review, lead), optionally composed with Relatum \
                 domain_packs and Chisel verification_contract. Kinds: {}.",
                kinds.join(", ")
            )),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                (
                    "properties",
                    Value::obj(vec![
                        (
                            "kind",
                            Value::obj(vec![
                                ("type", Value::str("string")),
                                ("description", Value::str("Which role kernel or template, for example builder, critic, scout, debugger, scout_brief.")),
                            ]),
                        ),
                        (
                            "domain_packs",
                            Value::obj(vec![
                                ("type", Value::str("array")),
                                ("items", Value::obj(vec![("type", Value::str("string"))])),
                                ("description", Value::str("Optional Relatum <id>#<slug> DomainPack playbook IDs to compose into the role card.")),
                            ]),
                        ),
                        (
                            "verification_contract",
                            Value::obj(vec![
                                ("type", Value::str("object")),
                                ("description", Value::str("Optional Chisel verification_contract (R0/R1/R2/R3) injected identically into builder, runner, and critic/reviewer cards.")),
                            ]),
                        ),
                        (
                            "project_root",
                            Value::obj(vec![
                                ("type", Value::str("string")),
                                ("description", Value::str("Optional repository root to load specs, verification_contract, and Praxis context from.")),
                            ]),
                        ),
                    ]),
                ),
                ("required", Value::Array(vec![Value::str("kind")])),
                ("additionalProperties", Value::Bool(false)),
            ]),
        ),
        ("annotations", read_only()),
    ])
}

pub fn lint_def() -> Value {
    Value::obj(vec![
        ("name", Value::str(LINT_TOOL)),
        (
            "description",
            Value::str(
                "Lint a coordinator brief before dispatch: token/file reading estimate, static anti-smuggling \
                 checks (localhost mocks, dummy fallbacks, synthetic fixtures, --skip/--no-strict waivers, \
                 liveness-only > 0 checks), and H2 #L<start>-L<end> seam handoff index verification. \
                 Params: text (string, required), project_root? (string).",
            ),
        ),
        (
            "inputSchema",
            Value::obj(vec![
                ("type", Value::str("object")),
                (
                    "properties",
                    Value::obj(vec![
                        (
                            "text",
                            Value::obj(vec![
                                ("type", Value::str("string")),
                                ("description", Value::str("The brief, as you would send it.")),
                            ]),
                        ),
                        (
                            "project_root",
                            Value::obj(vec![
                                ("type", Value::str("string")),
                                ("description", Value::str("Optional repository root to resolve brief file paths against.")),
                            ]),
                        ),
                    ]),
                ),
                ("required", Value::Array(vec![Value::str("text")])),
                ("additionalProperties", Value::Bool(false)),
            ]),
        ),
        ("annotations", read_only()),
    ])
}

/// Added to a failed call of a store tool whose store does not exist yet
/// (an older tool that does not create it on first write).
pub fn needs_init(tool: &str, store: &str) -> String {
    format!(
        "{tool} failed and this project has no {store} store yet. Fix: call harness_init (it creates the \
         missing note, board and claim stores), then call {tool} again."
    )
}

/// A tool result holding one text item.
pub fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    let item = Value::obj(vec![
        ("type", Value::str("text")),
        ("text", Value::str(text)),
    ]);
    let mut v = Value::obj(vec![("content", Value::Array(vec![item]))]);
    if is_error {
        v.set("isError", Value::Bool(true));
    }
    v
}

pub fn unavailable(tool: &str, backend: &str, why: &str) -> String {
    format!(
        "{tool} failed: backend \"{backend}\" is unavailable: {why}. \
         Fix: make sure its server is installed and on PATH (run `mem-harness doctor`); \
         harness_status shows its state. The next call starts it again."
    )
}

/// A call cut short because the harness itself is stopping (its client
/// closed stdin): nothing is wrong with the backend.
pub fn shutting_down(tool: &str, backend: &str, why: &str) -> String {
    format!(
        "{tool} did not finish: the harness is shutting down, so backend \"{backend}\" \
         was stopped ({why})."
    )
}

pub fn panicked(tool: &str, backend: &str, why: &str) -> String {
    format!(
        "{tool} failed: the harness's client for backend \"{backend}\" panicked: {why}. \
         This is a bug; retry once, and check harness_status."
    )
}

pub fn timeout(tool: &str, backend: &str, why: &str) -> String {
    format!(
        "{tool} failed: backend \"{backend}\" did not answer in time: {why}. \
         The work may still be running there; retry with a smaller request, or check harness_status."
    )
}
