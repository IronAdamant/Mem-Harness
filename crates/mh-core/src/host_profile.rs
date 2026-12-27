//! First-class host adaptation (`--host agy | claude | generic`).
//!
//! Eliminates leaked Claude Code assumptions across allow-lists, ownership
//! wording, and native-overlap tool menus while keeping project stores 100%
//! shared between hosts.

/// Supported AI coding host environments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind {
    Agy,
    Claude,
    Generic,
}

impl HostKind {
    /// Strict case-insensitive parser for `--host` and config values.
    pub fn parse(raw: &str) -> Option<HostKind> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agy" | "antigravity" => Some(HostKind::Agy),
            "claude" | "claude-code" | "claudecode" => Some(HostKind::Claude),
            "generic" => Some(HostKind::Generic),
            _ => None,
        }
    }

    /// Canonical wire/CLI identifier (`agy`, `claude`, `generic`).
    pub fn as_str(self) -> &'static str {
        match self {
            HostKind::Agy => "agy",
            HostKind::Claude => "claude",
            HostKind::Generic => "generic",
        }
    }

    /// Detect whether the current process is running inside a `legatus wrap`
    /// kernel sandbox (`LEGATUS_WRAPPED=1`) and return its isolation tier.
    pub fn wrapped_sandbox_tier() -> Option<String> {
        let vars: Vec<(String, String)> = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        Self::wrapped_sandbox_tier_from_pairs(pairs)
    }

    /// Deterministic `LEGATUS_WRAPPED` / `LEGATUS_ISOLATION_TIER` detector for unit testing.
    pub fn wrapped_sandbox_tier_from_pairs<'a, I>(vars: I) -> Option<String>
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let mut wrapped = false;
        let mut tier: Option<String> = None;
        for (k, v) in vars {
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            if k.eq_ignore_ascii_case("LEGATUS_WRAPPED") {
                let lo = val.to_ascii_lowercase();
                if matches!(lo.as_str(), "1" | "true" | "yes") {
                    wrapped = true;
                }
            } else if k.eq_ignore_ascii_case("LEGATUS_ISOLATION_TIER") {
                let clean: String = val
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    .take(64)
                    .collect();
                if !clean.is_empty() {
                    tier = Some(clean);
                }
            }
        }
        if !wrapped {
            return None;
        }
        if tier
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("policy_only"))
        {
            return None;
        }
        Some(tier.unwrap_or_else(|| "wrapped".to_string()))
    }

    /// Detect host kind from process environment variables when no explicit
    /// `--host` flag was provided.
    pub fn detect_from_env() -> HostKind {
        let vars: Vec<(String, String)> = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        Self::detect_from_pairs(pairs)
    }

    /// Deterministic environment detector for unit testing.
    pub fn detect_from_pairs<'a, I>(vars: I) -> HostKind
    where
        I: IntoIterator<Item = (&'a str, &'a str)>,
    {
        let mut explicit: Option<HostKind> = None;
        let mut saw_agy = false;
        let mut saw_claude = false;
        for (k, v) in vars {
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            let up = k.to_ascii_uppercase();
            if up == "MEM_HARNESS_HOST" {
                if let Some(parsed) = Self::parse(val) {
                    explicit = Some(parsed);
                }
            } else if up.starts_with("ANTIGRAVITY_") || up.starts_with("AGY_") {
                saw_agy = true;
            } else if up == "CLAUDECODE" || up.starts_with("CLAUDE_CODE_") {
                saw_claude = true;
            }
        }
        if let Some(h) = explicit {
            return h;
        }
        if saw_agy {
            return HostKind::Agy;
        }
        if saw_claude {
            return HostKind::Claude;
        }
        HostKind::Claude
    }
}

/// Host-specific capability adapter controlling tool-name formatting,
/// ownership text, and AGY native-overlap suppression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostProfile {
    pub kind: HostKind,
    /// When `true`, keep `hub` locks/messaging and watchman tools in the
    /// default AGY listed menu for multi-agent shared-worktree coordination.
    pub shared_worktree_locks: bool,
}

impl Default for HostProfile {
    fn default() -> Self {
        Self {
            kind: HostKind::Claude,
            shared_worktree_locks: false,
        }
    }
}

/// AGY-overlapping legacy backend tools muted from the default top-level AGY
/// menu unless `shared_worktree_locks` is explicitly enabled. All remain
/// callable directly or via `harness_call`.
const AGY_NATIVE_OVERLAP_EXACT: &[&str] = &[
    "libellus_board",
    "hub_acquire_lock",
    "hub_release_lock",
    "hub_list_locks",
    "hub_who",
    "hub_send_message",
    "hub_manage_messages",
    "hub_broadcast",
    "hub_hand_back",
    "hub_get_hand_backs",
    "hub_list_agents",
    "hub_heartbeat",
    "hub_register",
    "hub_register_agent",
    "hub_deregister",
    "hub_deregister_agent",
];

impl HostProfile {
    pub fn for_host(kind: HostKind, shared_worktree_locks: bool) -> Self {
        Self {
            kind,
            shared_worktree_locks,
        }
    }

    pub fn detect(shared_worktree_locks: bool) -> Self {
        Self {
            kind: HostKind::detect_from_env(),
            shared_worktree_locks,
        }
    }

    /// Host-native read-only tool names prefixed to `allow_list`.
    pub fn read_only_host_tools(&self) -> &'static [&'static str] {
        match self.kind {
            HostKind::Agy => &["read_file", "run_command", "call_mcp_tool"],
            HostKind::Claude => &["Read", "Glob", "Grep"],
            HostKind::Generic => &["read_file", "search_files"],
        }
    }

    /// Host-native tool names for documentation/help parity (`Bash` under Claude).
    pub fn shell_tool_name(&self) -> &'static str {
        match self.kind {
            HostKind::Agy => "run_command",
            HostKind::Claude => "Bash",
            HostKind::Generic => "shell",
        }
    }

    /// Format one MCP tool name for this host's allow-list syntax.
    pub fn format_mcp_tool(&self, server: &str, exposed_tool: &str) -> String {
        match self.kind {
            HostKind::Claude => format!("mcp__{server}__{exposed_tool}"),
            HostKind::Agy | HostKind::Generic => exposed_tool.to_string(),
        }
    }

    /// Build the read-only `allow_list` line for this host profile.
    pub fn allow_line(&self, server: &str, read_only_tools: &[String]) -> String {
        let mut parts: Vec<String> = self
            .read_only_host_tools()
            .iter()
            .map(|t| (*t).to_string())
            .collect();
        for tool in read_only_tools {
            if is_lead_only_tool(tool) {
                continue;
            }
            parts.push(self.format_mcp_tool(server, tool));
        }
        format!("tools: {}", parts.join(", "))
    }

    /// Build the `reviewer_allow_list` line adding seeded-fault tools.
    pub fn reviewer_line(
        &self,
        server: &str,
        read_only_tools: &[String],
        seeded_tools: &[(String, String)],
    ) -> String {
        let mut line = self.allow_line(server, read_only_tools);
        for (tool, _) in seeded_tools {
            if is_lead_only_tool(tool) {
                continue;
            }
            line.push_str(&format!(", {}", self.format_mcp_tool(server, tool)));
        }
        line
    }

    /// Host-aware wording for the `sub-agent-registry` ownership entry.
    pub fn sub_agent_ownership_why(&self) -> &'static str {
        match self.kind {
            HostKind::Agy => {
                "Antigravity (AGY) tracks its own sub-agents natively; the harness names them"
            }
            HostKind::Claude => "Claude Code tracks its own sub-agents; the harness names them",
            HostKind::Generic => "The host tracks its own sub-agents; the harness names them",
        }
    }

    /// Returns `true` when `exposed_tool` should be muted from the default
    /// listed menu under `--host agy` because AGY provides the capability
    /// natively (unless `shared_worktree_locks: true`).
    pub fn is_native_overlap_muted(&self, exposed_tool: &str) -> bool {
        if self.kind != HostKind::Agy || self.shared_worktree_locks {
            return false;
        }
        exposed_tool.starts_with("vigil_") || AGY_NATIVE_OVERLAP_EXACT.contains(&exposed_tool)
    }
}

/// Boolean/flag environment variable keys that identify a sub-agent execution context
/// (aligned with `Legatus/dispatcher.rs`).
const SUBAGENT_BOOL_ENV_KEYS: &[&str] = &[
    "MEM_HARNESS_SUBAGENT",
    "HARNESS_SUBAGENT",
    "LEGATUS_SUBAGENT",
    "CLAUDE_CODE_SUBAGENT",
    "CLAUDE_SUBAGENT",
    "CLAUDE_AGENT_ID",
    "AGY_SUBAGENT",
    "AGY_SUBAGENT_ID",
    "ANTIGRAVITY_SUBAGENT",
    "SUBAGENT_ID",
    "SWARM_WORKER",
    "SUBAGENT_SESSION",
    "IS_SUBAGENT",
    "LEGATUS_RUN_ID",
];

fn is_falsy_flag(low: &str) -> bool {
    matches!(low, "0" | "false" | "no" | "off")
}

/// Returns `true` when `vars` indicate a sub-agent rather than the lead/coordinator
/// or a human at a terminal (case-insensitive for Windows).
pub fn is_subagent_env_in<'a, I>(vars: I) -> bool
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut agy_conv: Option<&str> = None;
    let mut agy_root_conv: Option<&str> = None;
    let mut agy_source_meta: Option<&str> = None;
    for (k, v) in vars {
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        let upper = k.to_ascii_uppercase();
        let low = val.to_ascii_lowercase();
        if upper == "MEM_HARNESS_AGENT_ID" {
            if matches!(low.as_str(), "main" | "lead" | "coordinator") || is_falsy_flag(&low) {
                continue;
            }
            return true;
        }
        if SUBAGENT_BOOL_ENV_KEYS.contains(&upper.as_str()) {
            if is_falsy_flag(&low) {
                continue;
            }
            return true;
        }
        if upper == "ANTIGRAVITY_CONVERSATION_ID" {
            agy_conv = Some(val);
        } else if upper == "ANTIGRAVITY_ROOT_CONVERSATION_ID" {
            agy_root_conv = Some(val);
        } else if upper == "ANTIGRAVITY_SOURCE_METADATA" {
            agy_source_meta = Some(val);
        }
    }
    if let (Some(conv), Some(root)) = (agy_conv, agy_root_conv) {
        return !conv.eq_ignore_ascii_case(root);
    }
    if let Some(meta_raw) = agy_source_meta {
        if let Ok(v) = mh_json::parse(meta_raw) {
            let meta_conv = v
                .get("conversationId")
                .or_else(|| v.get("conversation_id"))
                .and_then(mh_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let meta_root = v
                .get("rootConversationId")
                .or_else(|| v.get("root_conversation_id"))
                .and_then(mh_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let (Some(conv), Some(root)) = (agy_conv.or(meta_conv), agy_root_conv.or(meta_root))
            {
                if !conv.eq_ignore_ascii_case(root) {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns `true` when the current process environment indicates a sub-agent.
pub fn is_subagent_env() -> bool {
    let vars: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    is_subagent_env_in(pairs)
}

/// Normalize camelCase, PascalCase, and kebab-case tool/argument identifiers
/// into canonical lowercase snake_case (`ApplyPatch` -> `apply_patch`,
/// `HarnessCall` -> `harness_call`, `legatus-dispatch` -> `legatus_dispatch`,
/// `file-path` -> `file_path`, `MR2-L-2`, `MR2-L-3`).
pub fn normalize_tool_key(name: &str) -> String {
    let trimmed = name.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut out = String::with_capacity(trimmed.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c == '-' {
            out.push('_');
        } else if c.is_ascii_uppercase() {
            let prev_lower_or_digit =
                i > 0 && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit());
            let prev_upper = i > 0 && chars[i - 1].is_ascii_uppercase();
            let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if (prev_lower_or_digit || (prev_upper && next_lower)) && !out.ends_with('_') {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// Tools strictly reserved for the lead/coordinator and NEVER included in
/// sub-agent allow-lists or executable by sub-agents (`harness_measure` and
/// every `legatus_*` cross-model dispatch tool). Handles Claude `mcp__server__tool`,
/// colon-prefixed `server:tool`, AGY single-underscore `mcp_mem-harness_tool`,
/// camelCase/PascalCase (`HarnessMeasure`, `LegatusDispatch`), and kebab-case
/// (`harness-measure`, `legatus-dispatch`, `MR2-L-2`).
pub fn is_lead_only_tool(exposed_tool: &str) -> bool {
    let raw = exposed_tool.trim();
    let bare = raw.rsplit("__").next().unwrap_or(raw);
    let bare = bare.rsplit(':').next().unwrap_or(bare);
    let low = normalize_tool_key(bare);
    let stripped = low.strip_prefix("mcp_mem_harness_").unwrap_or(&low);
    if stripped == "harness_measure" || stripped.starts_with("legatus_") || stripped == "legatus" {
        return true;
    }
    if low.starts_with("mcp_") {
        return low.ends_with("_harness_measure")
            || low.contains("_legatus_")
            || low.ends_with("_legatus");
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_host_kind_with_explicit_override_precedence() {
        assert_eq!(HostKind::parse("agy"), Some(HostKind::Agy));
        assert_eq!(HostKind::parse("CLAUDE"), Some(HostKind::Claude));
        assert_eq!(HostKind::parse("generic"), Some(HostKind::Generic));
        assert_eq!(HostKind::parse("unknown"), None);

        assert_eq!(
            HostKind::detect_from_pairs([("ANTIGRAVITY_SESSION_ID", "abc")]),
            HostKind::Agy
        );
        assert_eq!(
            HostKind::detect_from_pairs([("CLAUDECODE", "1")]),
            HostKind::Claude
        );
        assert_eq!(
            HostKind::detect_from_pairs([("CLAUDECODE", "1"), ("MEM_HARNESS_HOST", "agy"),]),
            HostKind::Agy
        );
    }

    #[test]
    fn formats_host_aware_allow_lists_and_suppresses_agy_native_overlaps() {
        let agy = HostProfile::for_host(HostKind::Agy, false);
        let tools = vec![
            "harness_status".to_string(),
            "stele_find_references".to_string(),
            "legatus_status".to_string(),
            "harness_measure".to_string(),
        ];
        let line = agy.allow_line("mem-harness", &tools);
        assert_eq!(
            line,
            "tools: read_file, run_command, call_mcp_tool, harness_status, stele_find_references"
        );
        assert!(agy.is_native_overlap_muted("vigil_stale"));
        assert!(agy.is_native_overlap_muted("hub_send_message"));
        assert!(agy.is_native_overlap_muted("hub_register_agent"));
        assert!(agy.is_native_overlap_muted("hub_deregister_agent"));
        assert!(agy.is_native_overlap_muted("libellus_board"));
        assert!(!agy.is_native_overlap_muted("stele_find_references"));
        assert!(!agy.is_native_overlap_muted("harness_code_impact"));

        let agy_locks = HostProfile::for_host(HostKind::Agy, true);
        assert!(!agy_locks.is_native_overlap_muted("hub_acquire_lock"));
        assert!(!agy_locks.is_native_overlap_muted("vigil_stale"));

        let claude = HostProfile::for_host(HostKind::Claude, false);
        let cline = claude.allow_line("mem-harness", &tools);
        assert_eq!(
            cline,
            "tools: Read, Glob, Grep, mcp__mem-harness__harness_status, mcp__mem-harness__stele_find_references"
        );
        assert!(!claude.is_native_overlap_muted("vigil_stale"));
        assert!(agy.sub_agent_ownership_why().contains("Antigravity"));
        assert!(claude.sub_agent_ownership_why().contains("Claude Code"));
    }

    #[test]
    fn mr1_25_detects_legatus_and_mem_harness_subagent_env_case_insensitively() {
        for key in [
            "LEGATUS_SUBAGENT",
            "legatus_subagent",
            "Legatus_Subagent",
            "MEM_HARNESS_SUBAGENT",
            "mem_harness_subagent",
            "Mem_Harness_Subagent",
        ] {
            assert!(
                is_subagent_env_in([(key, "1")]),
                "{key}=1 must be detected as subagent"
            );
            assert!(
                !is_subagent_env_in([(key, "   ")]),
                "whitespace-only {key} must not trigger subagent"
            );
        }
        assert!(!is_subagent_env_in([(
            "MEM_HARNESS_AGENT_ID",
            "coordinator"
        )]));
        assert!(!is_subagent_env_in([("PATH", "/usr/bin")]));
    }

    #[test]
    fn detects_live_agy_subagent_when_conversation_differs_from_root() {
        // Equal IDs (trimmed, case-insensitive) => root lead, NOT sub-agent.
        assert!(!is_subagent_env_in([
            ("ANTIGRAVITY_CONVERSATION_ID", "conv-abc-123"),
            ("ANTIGRAVITY_ROOT_CONVERSATION_ID", "conv-abc-123"),
        ]));
        assert!(!is_subagent_env_in([
            ("antigravity_conversation_id", "  CONV-ABC-123 "),
            ("ANTIGRAVITY_ROOT_CONVERSATION_ID", "conv-abc-123"),
        ]));
        // Only one present or empty => not detected as sub-agent.
        assert!(!is_subagent_env_in([(
            "ANTIGRAVITY_CONVERSATION_ID",
            "conv-child"
        )]));
        assert!(!is_subagent_env_in([
            ("ANTIGRAVITY_CONVERSATION_ID", "conv-child"),
            ("ANTIGRAVITY_ROOT_CONVERSATION_ID", "   "),
        ]));
        // Both non-empty and unequal => native AGY sub-agent.
        assert!(is_subagent_env_in([
            ("ANTIGRAVITY_CONVERSATION_ID", "conv-child-999"),
            ("ANTIGRAVITY_ROOT_CONVERSATION_ID", "conv-root-001"),
        ]));
    }

    #[test]
    fn meta1_p2_m7_subagent_env_falsy_values_unified_vars_and_source_metadata() {
        // Falsy values ("0", "false", "no", "off") must NOT trigger subagent on bool vars.
        for key in [
            "LEGATUS_SUBAGENT",
            "MEM_HARNESS_SUBAGENT",
            "SWARM_WORKER",
            "SUBAGENT_SESSION",
            "IS_SUBAGENT",
            "LEGATUS_RUN_ID",
        ] {
            for falsy in ["0", "false", "FALSE", "no", "No", "off", "OFF"] {
                assert!(
                    !is_subagent_env_in([(key, falsy)]),
                    "{key}={falsy} must be treated as falsy (not subagent)"
                );
            }
            assert!(
                is_subagent_env_in([(key, "1")]),
                "{key}=1 must trigger subagent"
            );
        }
        assert!(is_subagent_env_in([("LEGATUS_RUN_ID", "run-abc-123")]));

        // `ANTIGRAVITY_SOURCE_METADATA` JSON detects subagent when conversationId != rootConversationId.
        assert!(is_subagent_env_in([(
            "ANTIGRAVITY_SOURCE_METADATA",
            r#"{"conversationId":"conv-child","rootConversationId":"conv-root"}"#,
        )]));
        assert!(!is_subagent_env_in([(
            "ANTIGRAVITY_SOURCE_METADATA",
            r#"{"conversationId":"conv-root","rootConversationId":"conv-root"}"#,
        )]));
        assert!(!is_subagent_env_in([(
            "ANTIGRAVITY_SOURCE_METADATA",
            "not-json",
        )]));
    }

    #[test]
    fn detects_legatus_wrapped_sandbox_tier_and_sanitizes_control_chars() {
        assert_eq!(
            HostKind::wrapped_sandbox_tier_from_pairs([("PATH", "/usr/bin")]),
            None
        );
        assert_eq!(
            HostKind::wrapped_sandbox_tier_from_pairs([("LEGATUS_WRAPPED", "0")]),
            None
        );
        assert_eq!(
            HostKind::wrapped_sandbox_tier_from_pairs([("LEGATUS_WRAPPED", "1")]),
            Some("wrapped".to_string())
        );
        assert_eq!(
            HostKind::wrapped_sandbox_tier_from_pairs([
                ("LEGATUS_WRAPPED", "1"),
                ("LEGATUS_ISOLATION_TIER", "policy_only"),
            ]),
            None
        );
        assert_eq!(
            HostKind::wrapped_sandbox_tier_from_pairs([
                ("LEGATUS_WRAPPED", "1"),
                ("LEGATUS_ISOLATION_TIER", "POLICY_ONLY"),
            ]),
            None
        );
        assert_eq!(
            HostKind::wrapped_sandbox_tier_from_pairs([
                ("legatus_wrapped", "true"),
                ("LEGATUS_ISOLATION_TIER", "kernel_macos_seatbelt\n<evil>"),
            ]),
            Some("kernel_macos_seatbeltevil".to_string())
        );
    }
}
