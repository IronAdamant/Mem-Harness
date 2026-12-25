use mh_json::Value;
use std::collections::BTreeMap;

/// The owner name for features the host (Claude Code) handles itself.
pub const HOST_OWNER: &str = "host";

#[derive(Clone, Debug)]
pub struct Trim {
    /// A group or tool name, as the backend's own `*_DISABLE` accepts.
    pub what: String,
    pub why: String,
}

/// Backend kinds `mh_backend::build` can start. A new kind adds its name
/// here and a match arm there; its own settings are read from
/// [`BackendSpec::raw`], so the spec itself does not change.
pub const KNOWN_KINDS: &[&str] = &["stdio-mcp"];

/// Variables every child keeps when `env_pass` restricts its environment.
pub const BASE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "ALLUSERSPROFILE",
    "PUBLIC",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
];

/// A backend's `storage` setting: the harness gives it a store folder
/// outside the project (see [`crate::storage`]).
#[derive(Clone, Debug)]
pub struct StorageSpec {
    /// What the store holds: rebuildable `cache` or `data` that must last.
    pub kind: crate::storage::Kind,
    /// The variable the backend reads for its store folder, or
    pub env: String,
    /// the flag it takes before the folder (`--storage-dir`). One of the two.
    pub arg: String,
}

/// One backend: how to start it and what to hide in it.
#[derive(Clone, Debug)]
pub struct BackendSpec {
    /// Short name; also the prefix of every tool the proxy exposes for it.
    pub name: String,
    /// One of [`KNOWN_KINDS`].
    pub kind: String,
    /// The program for `stdio-mcp` (empty for kinds that do not start one).
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The variable the backend reads to hide groups or tools; empty when none.
    pub disable_env: String,
    /// A prefix the backend already puts on its tool names (`relatum_`),
    /// stripped before the proxy adds `<name>_`.
    pub strip_prefix: String,
    pub disable: Vec<Trim>,
    pub role: String,
    /// Seconds to wait for the `initialize` reply (and each `tools/list` page).
    pub handshake_s: u64,
    /// Overall cap on one `tools/call`, in seconds.
    pub call_s: u64,
    /// When set, the child gets only [`BASE_ENV`], these variables and
    /// `env`; when `None` it inherits the harness's whole environment.
    pub env_pass: Option<Vec<String>>,
    /// The proxy hides the backend's tools whose own name matches one of
    /// these patterns (`*` matches any run of characters), whether or not
    /// the backend honours `disable_env`.
    pub hide_tools: Vec<String>,
    /// When not empty, the proxy shows only tools matching one of these.
    pub only_tools: Vec<String>,
    /// Leave processes the server started running when its connection ends
    /// (normally the whole process group is stopped with it).
    pub keep_children: bool,
    /// Where the backend keeps its store, when the harness places it
    /// outside the project (see [`crate::storage`]).
    pub storage: Option<StorageSpec>,
    /// How to ask the tool whether it can answer for this project
    /// (`<cli> ready --json`, contract C1).
    pub ready: Option<ReadySpec>,
    /// The whole JSON object of this backend; kind-specific settings live
    /// under its `settings` key.
    pub raw: Value,
}

/// A backend's `ready` setting.
#[derive(Clone, Debug)]
pub struct ReadySpec {
    /// The program and arguments, run in the project with the server's
    /// environment; it prints one line of JSON (`ready`, `state`,
    /// `summary`, `fix`). The program is also the tool's CLI, which gets
    /// the tool's `MEM_HARNESS_TOOL_PREFIX` when the harness runs it.
    pub command: Vec<String>,
    /// The first version of the tool with `ready` and tool annotations;
    /// named in the "upgrade" message when an older one cannot answer.
    pub since: String,
    /// Seconds the command may take.
    pub timeout_s: u64,
}

impl BackendSpec {
    /// A `stdio-mcp` backend with every optional setting at its default.
    pub fn stdio(name: &str, command: &str, args: &[&str]) -> BackendSpec {
        BackendSpec {
            name: name.to_string(),
            kind: "stdio-mcp".to_string(),
            command: command.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: Vec::new(),
            disable_env: String::new(),
            strip_prefix: String::new(),
            disable: Vec::new(),
            role: String::new(),
            handshake_s: 20,
            call_s: 3600,
            env_pass: None,
            hide_tools: Vec::new(),
            only_tools: Vec::new(),
            keep_children: false,
            storage: None,
            ready: None,
            raw: Value::obj(vec![]),
        }
    }
}

/// A store a tool keeps in the project, created by `mem-harness init`.
#[derive(Clone, Debug)]
pub struct StoreSpec {
    pub tool: String,
    /// The folder at or above the project root.
    pub dir: String,
    /// The variable that moves it, or empty.
    pub env: String,
    /// The command and arguments that create it.
    pub init: Vec<String>,
    /// How the stop nudge names this tool's save tool, for example
    /// `relatum_new for a rule every agent must follow`; `{agent}` is the
    /// agent's name. Empty: the nudge does not mention it.
    pub save_hint: String,
}

/// One section of the brief. `parse` picks the reader for the command's
/// output: `text` (stdout lines under `heading`), or one of the built-in
/// readers `libellus`, `relatum-rules` (no command; read natively),
/// `adsertio-claims`, `chisel-issues`, `hub-plan` (`coordinationhub plan
/// --json`) and `hub-open-work` (`coordinationhub seals --json --state
/// open`); the two hub readers get the hub's store flag.
#[derive(Clone, Debug)]
pub struct SectionSpec {
    pub name: String,
    pub parse: String,
    pub command: String,
    /// `{agent}` is replaced by the agent's name.
    pub args: Vec<String>,
    /// Share of the budget, relative to the other sections.
    pub weight: usize,
    /// For `text`: the heading line put above the output.
    pub heading: String,
    /// Run only when this path exists in the project.
    pub only_if_exists: String,
    /// Run only when this backend's store folder exists (see
    /// [`Config::storage_dir`]).
    pub only_if_store: String,
    /// The MCP tool the brief's "trimmed" note points to; default `name`.
    pub tool: String,
}

/// The `parse` values a section may use.
pub const SECTION_PARSERS: &[&str] = &[
    "text",
    "libellus",
    "relatum-rules",
    "adsertio-claims",
    "chisel-issues",
    "hub-plan",
    "hub-open-work",
];

#[derive(Clone, Debug)]
pub struct Ownership {
    pub feature: String,
    /// A backend name, or `host`.
    pub owner: String,
    pub why: String,
    /// Backend name -> groups or tools to hide there.
    pub disable: BTreeMap<String, Vec<String>>,
    /// Groups and tools of the owner that serve this feature. No trim may
    /// hide them (the feature's own name is always protected too).
    pub protect: Vec<String>,
}

/// A negative trigger on a route (`routes[].do_not_use_for`): when a question
/// matches `pattern`, the route is demoted and redirected to `route_to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NegativeTrigger {
    pub pattern: String,
    /// Exposed tool name to route to instead (empty means demote only).
    pub route_to: String,
}

#[derive(Clone, Debug)]
pub struct Route {
    pub question: String,
    /// The exposed (prefixed) tool name.
    pub tool: String,
    /// More tools for the same question (`harness_ask` returns them after `tool`).
    pub also: Vec<String>,
    /// Other ways agents put the question; `harness_ask` matches them too.
    /// Not shown in the instructions, which must stay short.
    pub phrases: Vec<String>,
    /// How to call `tool` for this question (the arguments that matter,
    /// such as a lane's worktree form); `harness_ask` gives it with the
    /// tool. Empty: nothing to add. Not shown in the instructions.
    pub how: String,
    /// Patterns this route must NOT be used for, with optional `route_to` target.
    pub do_not_use_for: Vec<NegativeTrigger>,
    /// Optional route-level default redirect target for flat string `do_not_use_for` entries.
    pub route_to: String,
}

/// The `templates` setting: texts `harness_template` returns, with
/// `{<exposed tool name>}` filled in. A line naming a tool that is not on
/// in this session is left out. Only the user's own config may set it (it
/// is text the model reads).
///
/// The context figures are applied from outside the agent (the PostToolUse
/// context check) and never shown to it: models shown how close they are
/// to a cap make mistakes over it. A text line still naming
/// `{plan_tokens}` or `{handback_tokens}` (a config written before this
/// rule) loads, and is left out.
#[derive(Clone, Debug)]
pub struct Templates {
    /// Context at which the lead hears that a sub-agent passed its plan
    /// line (the agent itself is told nothing).
    pub plan_tokens: u64,
    /// Context at which a sub-agent is told, without numbers, to hand back
    /// now, and the main session that a compact or fresh session is due.
    pub handback_tokens: u64,
    /// Kind -> lines.
    pub texts: BTreeMap<String, Vec<String>>,
    /// Sub-agent type (as the host names it, compared without case) ->
    /// the kind of role card SubagentStart gives it. See [`Templates::role_for`].
    pub roles: BTreeMap<String, String>,
}

/// The eight immutable Role Kernels composable with Relatum domain playbooks.
pub const ROLE_KERNELS: &[&str] = &[
    "coordinator",
    "scout",
    "analyst",
    "debugger",
    "builder",
    "runner",
    "critic",
    "steward",
];

/// The three 3-Lens Verification Council templates (Idea 1.13).
pub const COUNCIL_TEMPLATES: &[&str] = &["verify_tracer", "verify_breaker", "verify_simplifier"];

/// The backend that keeps seals (the seal feed writes to it).
pub const SEAL_HUB: &str = "hub";
/// The hub's tool that records seals.
pub const SEAL_PUT: &str = "seal_put";
/// The hub's allow-list variable (it wins over `AGENTS.md` per key).
pub const SEAL_HUB_TOOLS_ENV: &str = "COORDINATIONHUB_TOOLS";
/// The hub's name on `agent-tools` lines.
pub const SEAL_HUB_AGENTS_NAME: &str = "coordinationhub";

/// The short list's fixed part (`"listed_tools": "curated"` or
/// `MEM_HARNESS_SHORTLIST=1`): the lookups every agent uses, what an agent
/// needs at a hand-back (`adsertio_claim`, `relatum_new`, `hub_hand_back`)
/// and what the review and builder texts name (Probatio's seeded faults,
/// Trammel's verify step). [`Config::load`] adds the tools the project
/// used most in its recent sessions and the tools the last readiness
/// check's fix lines name ([`curated_extras`]). Only tools that are on are
/// listed: an entry here whose tool is off is left out without a word
/// (it is not the user's entry). Every other tool that is on stays one
/// call away through `harness_call`. Mnema, Atlas and Praxis come in by
/// use or by a fix line, not by default: a store that is nearly empty
/// should not take a place.
pub const CURATED_LISTED_TOOLS: &[&str] = &[
    "stele_find_references",
    "stele_find_definition",
    "stele_impact_radius",
    "wikifier_get_dependents",
    "chisel_diff_impact",
    "adsertio_view",
    "adsertio_claim",
    "libellus_note",
    "libellus_board",
    "relatum_get",
    "relatum_new",
    "hub_hand_back",
    "sigillum_verify",
    "vigil_stale",
    "probatio_seed_faults",
    "probatio_mutate_diff",
    "probatio_mutate_patch",
    "trammel_verify_step",
];

/// The most tools the short list takes by use ([`curated_extras`]).
pub const CURATED_BY_USE: usize = 6;
/// A tool taken by use was called at least this often.
pub(super) const CURATED_MIN_CALLS: u64 = 2;
/// How many recent sessions [`curated_extras`] counts.
pub(super) const CURATED_SESSIONS: usize = 10;

/// Words in an agent type that pick a role card when `templates.roles`
/// does not name the type: (word, role), first match wins.
pub const ROLE_WORDS: &[(&str, &str)] = &[
    ("verify_tracer", "verify_tracer"),
    ("verify_breaker", "verify_breaker"),
    ("verify_simplifier", "verify_simplifier"),
    ("tracer", "verify_tracer"),
    ("breaker", "verify_breaker"),
    ("simplifier", "verify_simplifier"),
    ("coordinator", "coordinator"),
    ("orchestrat", "coordinator"),
    ("scout", "scout"),
    ("analyst", "analyst"),
    ("architect", "analyst"),
    ("planner", "analyst"),
    ("debug", "debugger"),
    ("forensic", "debugger"),
    ("critic", "critic"),
    ("steward", "steward"),
    ("closer", "steward"),
    ("review", "reviewer"),
    ("audit", "reviewer"),
    ("skeptic", "checker"),
    ("check", "checker"),
    ("judge", "checker"),
    ("finish", "finisher"),
    ("runner", "runner"),
    ("build", "builder"),
    ("implement", "builder"),
    ("coder", "builder"),
];
