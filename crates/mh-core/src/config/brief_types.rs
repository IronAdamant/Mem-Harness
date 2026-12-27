use super::parse_helpers::placeholders;
use super::types::{Templates, ROLE_WORDS};

/// 300000 -> "300,000".
pub fn group_digits(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

impl Templates {
    /// The text of template `kind`: `{<tool>}` replaced by the tool's name
    /// when `on(tool)`, a line naming a tool that is not on left out, and a
    /// line naming a context figure (`{plan_tokens}`, `{handback_tokens}`)
    /// left out: no text shows an agent its own limit. Used by
    /// `harness_template` (with the live catalog) and SubagentStart.
    pub fn fill(&self, kind: &str, on: &dyn Fn(&str) -> bool) -> Result<String, String> {
        self.fill_named(kind, on).map(|(text, _)| text)
    }

    /// [`Templates::fill`], and the tool names the kept lines name, each
    /// once, in order (for [`Config::unlisted_line`]).
    pub fn fill_named(
        &self,
        kind: &str,
        on: &dyn Fn(&str) -> bool,
    ) -> Result<(String, Vec<String>), String> {
        let Some(lines) = self.texts.get(kind) else {
            let kinds: Vec<&str> = self.texts.keys().map(String::as_str).collect();
            let shown_kind: String = kind.chars().take(256).collect();
            return Err(format!(
                "unknown template {shown_kind:?}; kinds: {}",
                kinds.join(", ")
            ));
        };
        let mut out = Vec::new();
        let mut named: Vec<String> = Vec::new();
        'lines: for line in lines {
            let mut text = line.clone();
            let mut tools = Vec::new();
            for name in placeholders(line) {
                let value = match name {
                    _ if TEMPLATE_VARS.contains(&name) => continue 'lines,
                    tool if on(tool) => tool.to_string(),
                    _ => continue 'lines,
                };
                text = text.replace(&format!("{{{name}}}"), &value);
                tools.push(value);
            }
            for t in tools {
                if !named.contains(&t) {
                    named.push(t);
                }
            }
            out.push(text);
        }
        Ok((out.join("\n"), named))
    }

    /// Compose a Role Kernel card with optional Relatum DomainPack IDs
    /// (`<id>#<slug>`) and an optional shared Chisel `verification_contract`.
    pub fn compose_named(
        &self,
        kind: &str,
        on: &dyn Fn(&str) -> bool,
        domain_packs: &[String],
        contract: Option<&crate::contract::VerificationContract>,
        coordinator_non_ic: bool,
    ) -> Result<(String, Vec<String>), String> {
        let (mut text, mut named) = self.fill_named(kind, on)?;
        if kind == "coordinator" && coordinator_non_ic {
            text.push_str("\n- Non-IC mode active: direct file-write tools (Write, Edit, MultiEdit, NotebookEdit) are stripped and denied by PreToolUse; delegate all code edits to builder subagents.");
        }
        let packs: Vec<String> = domain_packs
            .iter()
            .map(|p| {
                let single: String = p
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                let trimmed = single.split_whitespace().collect::<Vec<_>>().join(" ");
                let capped: String = trimmed.chars().take(128).collect();
                crate::velum::fence::defang_prompt_sentinels(
                    &crate::velum::fence::defang_stored_data(&capped),
                )
            })
            .filter(|p| !p.is_empty())
            .take(16)
            .collect();
        if !packs.is_empty() && on("relatum_get") {
            text.push_str("\n\n## Domain Packs (Relatum)\n- Load each attached domain playbook section verbatim via relatum_get before acting: ");
            text.push_str(&packs.join(", "));
            if !named.iter().any(|n| n == "relatum_get") {
                named.push("relatum_get".to_string());
            }
        }
        if let Some(vc) = contract {
            if crate::contract::role_gets_verification_contract(kind) {
                text.push_str("\n\n");
                text.push_str(&vc.render_card_block());
            }
        }
        Ok((text, named))
    }

    /// The role card kind for a sub-agent type: `roles` first (exact, any
    /// case), then [`ROLE_WORDS`] in the type, else `general`. Only a kind
    /// that has a text is returned.
    pub fn role_for(&self, agent_type: &str) -> Option<&str> {
        let t = agent_type.trim().to_lowercase();
        let kind = self
            .roles
            .iter()
            .find(|(k, _)| k.to_lowercase() == t)
            .map(|(_, v)| v.as_str())
            .or_else(|| {
                ROLE_WORDS
                    .iter()
                    .find(|(w, _)| t.contains(w))
                    .map(|(_, r)| *r)
            })
            .unwrap_or("general");
        self.texts.get_key_value(kind).map(|(k, _)| k.as_str())
    }
}

/// The variables a template line may name besides tool names. Both are
/// context figures, which no agent is shown: a line naming one loads (a
/// config written for an earlier version) but is left out by
/// [`Templates::fill`].
pub const TEMPLATE_VARS: &[&str] = &["plan_tokens", "handback_tokens"];

#[derive(Clone, Debug)]
pub struct BriefConfig {
    pub budget_chars: usize,
    pub command_timeout_s: u64,
    /// Stop and SubagentStop: when a turn edited files but saved no note,
    /// rule or claim, ask once to save them before stopping.
    pub nudge_on_stop: bool,
    /// PostCompact: save the summary's "Not yet recorded" lines as Libellus notes.
    pub save_unrecorded_on_compact: bool,
    /// Tools that save memory, matched on the name after the last `__`.
    pub save_tools: Vec<String>,
    /// Path patterns of files that keep decisions (Claude Code's memory
    /// folder, hand-offs, design notes, a roadmap): an edit to one counts as
    /// a save, and is never a rules change. Matched against the path made
    /// relative to the project, or the whole `/`-separated path outside it.
    pub save_paths: Vec<String>,
    /// Tools that edit files.
    pub edit_tools: Vec<String>,
    /// Which turns the stop check asks about: `rules` (turns that changed
    /// a file matching `nudge_paths`, or whose last message states a
    /// decision) or `edits` (any turn that changed files, the 0.5 rule).
    pub nudge_when: String,
    /// Path patterns of configuration, rules and agent definitions
    /// (`nudge_when: rules`). See [`path_matches`].
    pub nudge_paths: Vec<String>,
    /// Words or phrases that make a last message "state a decision" (lower
    /// case, matched as whole words).
    pub decision_words: Vec<String>,
    /// Files a lead must never brief an edit to (guards, allow-lists, a
    /// gate's tables): path patterns, shown in the brief as code.
    pub protected: Vec<String>,
    /// PostToolUse: tell an agent once when its context passes
    /// `templates.plan_tokens` and again at `templates.handback_tokens`.
    pub context_check: bool,
    /// Stop and SubagentStop: feed the session record's token usage to
    /// `libellus spend --stdin` (only where the project's Libellus store exists).
    pub feed_spend: bool,
    /// SubagentStop: ask a builder that edited files once for its claims
    /// and untested-lines line when its final message has neither.
    pub ask_handback: bool,
    /// The main agent's hooks name a sub-agent of its session that has made
    /// no tool call for this many minutes (again at three times it); 0 is off.
    pub quiet_minutes: u64,
    /// PostToolUse: after an agent's first edit-tool call of a session, give
    /// it the `first-edit` template once (the main agent and `general` ones).
    pub first_edit_hint: bool,
    /// Save every sub-agent's hand-back (its `SubagentHandback` report, else
    /// its final message) to `.swarmwork/handbacks/` in the project, and
    /// tell the lead where.
    pub save_handbacks: bool,
    /// The most hand-back files kept; older ones are removed past it.
    pub handbacks_keep: u64,
    /// Hand-back files older than this many days are removed.
    pub handbacks_days: u64,
    /// Non-IC coordinator mode: strips/denies direct file-write tools for the
    /// main coordinator so all code edits are delegated to builder subagents.
    pub coordinator_non_ic: bool,
    /// 0-token conditional root activation: skip harness brief/rule injection
    /// on pure non-coding, non-repo Q&A prompts.
    pub conditional_activation: bool,
    /// Praxis External-RSI hook lifecycle mode: `off`, `shadow` (default),
    /// `canary`, or `autonomous`.
    pub praxis_mode: String,
    /// When `true` under `--host agy`, keep `hub` locks/messaging, `vigil`,
    /// and `libellus_board` in the default listed menu instead of muting
    /// AGY-overlapping tools.
    pub shared_worktree_locks: bool,
}

/// Default `brief.nudge_paths`: configuration, rules and agent definitions.
pub const DEFAULT_NUDGE_PATHS: &[&str] = &[
    ".claude/*",
    "*/.claude/*",
    ".agents/*",
    "*/.agents/*",
    "AGENTS.md",
    "*/AGENTS.md",
    "CLAUDE.md",
    "*/CLAUDE.md",
    "GEMINI.md",
    "*/GEMINI.md",
    ".mem-harness/*",
    ".swarmnotes/*",
    ".github/workflows/*",
    ".gitlab-ci.yml",
    ".cargo/config.toml",
    "rustfmt.toml",
    "clippy.toml",
    ".editorconfig",
    "deny.toml",
];

/// Default `brief.save_paths`: Claude Code's memory folder and the usual
/// record files.
pub const DEFAULT_SAVE_PATHS: &[&str] = &[
    "*/.claude/projects/*/memory/*",
    "HANDOFF.md",
    "*/HANDOFF.md",
    "ROADMAP.md",
    "*/ROADMAP.md",
    "DESIGN.md",
    "*/DESIGN.md",
    "docs/design/*",
    "*/docs/design/*",
    "docs/decisions/*",
    "*/docs/decisions/*",
    "docs/adr/*",
    "*/docs/adr/*",
];

/// Default `brief.decision_words`.
pub const DEFAULT_DECISION_WORDS: &[&str] = &[
    "decided",
    "decision",
    "we chose",
    "i chose",
    "from now on",
    "going forward",
    "dead end",
    "ruled out",
    "do not use",
    "never use",
    "always use",
];
