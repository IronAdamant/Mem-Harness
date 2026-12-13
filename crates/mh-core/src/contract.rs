//! Shared Section 2 suite contracts used by Mem-Harness core, hooks, proxy, and CLI.
//!
//! - **Contract 1 (`tool_ledger`)**: uniform 5-state honest tool ledger
//!   (`PASS | FAIL | NOT_INSTALLED | UNSUPPORTED_ENV | NOT_RUN`) validated by
//!   `Adsertio` `attestation:` and surfaced in `harness_status` and `doctor --json`.
//! - **Contract 5 (`verification_contract`)**: Chisel deterministic `R0 | R1 | R2`
//!   blast-radius contract injected identically into `builder`, `runner`, and
//!   `critic`/`reviewer` cards.

use mh_json::Value;

/// Maximum single-line length for `tool_ledger[*].tool`.
pub const LEDGER_TOOL_MAX: usize = 120;
/// Maximum single-line length for `tool_ledger[*].evidence`.
pub const LEDGER_EVIDENCE_MAX: usize = 300;

/// Contract 1 exact 5-state honest tool status enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Pass,
    Fail,
    NotInstalled,
    UnsupportedEnv,
    NotRun,
}

impl ToolStatus {
    /// Exact wire string required by Contract 1.
    pub fn as_str(self) -> &'static str {
        match self {
            ToolStatus::Pass => "PASS",
            ToolStatus::Fail => "FAIL",
            ToolStatus::NotInstalled => "NOT_INSTALLED",
            ToolStatus::UnsupportedEnv => "UNSUPPORTED_ENV",
            ToolStatus::NotRun => "NOT_RUN",
        }
    }

    /// Strict exact uppercase parser; any unknown string returns `None`.
    pub fn parse(s: &str) -> Option<ToolStatus> {
        match s {
            "PASS" => Some(ToolStatus::Pass),
            "FAIL" => Some(ToolStatus::Fail),
            "NOT_INSTALLED" => Some(ToolStatus::NotInstalled),
            "UNSUPPORTED_ENV" => Some(ToolStatus::UnsupportedEnv),
            "NOT_RUN" => Some(ToolStatus::NotRun),
            _ => None,
        }
    }
}

/// One entry in a Contract 1 `tool_ledger` array.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolLedgerEntry {
    pub tool: String,
    pub status: ToolStatus,
    pub evidence: String,
}

fn single_line(s: &str, max_chars: usize, fallback: &str) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let collapsed = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let base = if collapsed.is_empty() {
        fallback.to_string()
    } else {
        collapsed
    };
    if base.chars().count() <= max_chars {
        return base;
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = base.chars().take(keep).collect();
    out.push_str("...");
    out
}

impl ToolLedgerEntry {
    /// Build a validated single-line ledger entry obeying Contract 1 caps.
    pub fn new(tool: &str, status: ToolStatus, evidence: &str) -> ToolLedgerEntry {
        ToolLedgerEntry {
            tool: single_line(tool, LEDGER_TOOL_MAX, "unknown"),
            status,
            evidence: single_line(evidence, LEDGER_EVIDENCE_MAX, "no detail"),
        }
    }

    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            ("tool", Value::str(self.tool.clone())),
            ("status", Value::str(self.status.as_str())),
            ("evidence", Value::str(self.evidence.clone())),
        ])
    }
}

/// Serialize a slice of ledger entries to a JSON array value.
pub fn ledger_to_value(entries: &[ToolLedgerEntry]) -> Value {
    Value::Array(entries.iter().map(ToolLedgerEntry::to_value).collect())
}

/// Contract 5 critic blocking scope attached to a `VerificationContract`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CriticBlockingScope {
    pub enforce_full_sanitizer_matrix: bool,
    pub enforce_adversarial_gate_redteam: bool,
    pub enforce_zero_silent_p2: bool,
    pub max_remediation_cycles: u64,
}

impl CriticBlockingScope {
    /// Exact Contract 5 tier defaults (`R0`, `R1`, `R2`).
    pub fn for_tier(tier: &str) -> CriticBlockingScope {
        match tier {
            "R2" => CriticBlockingScope {
                enforce_full_sanitizer_matrix: true,
                enforce_adversarial_gate_redteam: true,
                enforce_zero_silent_p2: true,
                max_remediation_cycles: 2,
            },
            "R1" => CriticBlockingScope {
                enforce_full_sanitizer_matrix: false,
                enforce_adversarial_gate_redteam: false,
                enforce_zero_silent_p2: true,
                max_remediation_cycles: 2,
            },
            _ => CriticBlockingScope {
                enforce_full_sanitizer_matrix: false,
                enforce_adversarial_gate_redteam: false,
                enforce_zero_silent_p2: false,
                max_remediation_cycles: 0,
            },
        }
    }

    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            (
                "enforce_full_sanitizer_matrix",
                Value::Bool(self.enforce_full_sanitizer_matrix),
            ),
            (
                "enforce_adversarial_gate_redteam",
                Value::Bool(self.enforce_adversarial_gate_redteam),
            ),
            (
                "enforce_zero_silent_p2",
                Value::Bool(self.enforce_zero_silent_p2),
            ),
            (
                "max_remediation_cycles",
                Value::int(self.max_remediation_cycles as i64),
            ),
        ])
    }
}

/// Contract 5 `verification_contract` emitted by Chisel and injected
/// identically into `builder`, `runner`, and `critic`/`reviewer` cards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationContract {
    pub risk_tier: String,
    pub elevation_reasons: Vec<String>,
    pub required_oracles: Vec<String>,
    pub critic_blocking_scope: CriticBlockingScope,
}

impl VerificationContract {
    /// Parse either a raw `verification_contract` object or an enclosing
    /// Chisel `diff_impact` object carrying `"verification_contract": {...}`.
    pub fn from_value(v: &Value) -> Option<VerificationContract> {
        let vc = v.get("verification_contract").unwrap_or(v);
        let tier = vc
            .get("risk_tier")
            .or_else(|| v.get("risk_tier"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| matches!(*t, "R0" | "R1" | "R2"))?
            .to_string();
        let str_vec = |obj: &Value, key: &str| -> Vec<String> {
            obj.get(key)
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut reasons = str_vec(vc, "elevation_reasons");
        if reasons.is_empty() {
            reasons = str_vec(v, "elevation_reasons");
        }
        let oracles = str_vec(vc, "required_oracles");
        let defaults = CriticBlockingScope::for_tier(&tier);
        let scope = match vc.get("critic_blocking_scope") {
            Some(s) if s.as_object().is_some() => CriticBlockingScope {
                enforce_full_sanitizer_matrix: s
                    .get("enforce_full_sanitizer_matrix")
                    .and_then(Value::as_bool)
                    .unwrap_or(defaults.enforce_full_sanitizer_matrix),
                enforce_adversarial_gate_redteam: s
                    .get("enforce_adversarial_gate_redteam")
                    .and_then(Value::as_bool)
                    .unwrap_or(defaults.enforce_adversarial_gate_redteam),
                enforce_zero_silent_p2: s
                    .get("enforce_zero_silent_p2")
                    .and_then(Value::as_bool)
                    .unwrap_or(defaults.enforce_zero_silent_p2),
                max_remediation_cycles: s
                    .get("max_remediation_cycles")
                    .and_then(Value::as_i64)
                    .and_then(|n| u64::try_from(n).ok())
                    .unwrap_or(defaults.max_remediation_cycles),
            },
            _ => defaults,
        };
        Some(VerificationContract {
            risk_tier: tier,
            elevation_reasons: reasons,
            required_oracles: oracles,
            critic_blocking_scope: scope,
        })
    }

    pub fn to_value(&self) -> Value {
        Value::obj(vec![
            ("risk_tier", Value::str(self.risk_tier.clone())),
            (
                "elevation_reasons",
                Value::Array(
                    self.elevation_reasons
                        .iter()
                        .cloned()
                        .map(Value::str)
                        .collect(),
                ),
            ),
            (
                "required_oracles",
                Value::Array(
                    self.required_oracles
                        .iter()
                        .cloned()
                        .map(Value::str)
                        .collect(),
                ),
            ),
            (
                "critic_blocking_scope",
                self.critic_blocking_scope.to_value(),
            ),
        ])
    }

    /// Canonical Markdown block injected identically into `builder`, `runner`,
    /// and `critic`/`reviewer` cards so every role judges against one shared contract.
    pub fn render_card_block(&self) -> String {
        let reasons = if self.elevation_reasons.is_empty() {
            "none".to_string()
        } else {
            self.elevation_reasons.join("; ")
        };
        let oracles = if self.required_oracles.is_empty() {
            "none declared".to_string()
        } else {
            self.required_oracles.join(", ")
        };
        let s = &self.critic_blocking_scope;
        format!(
            "## Verification Contract (Chisel)\n\
             - risk_tier: {}\n\
             - elevation_reasons: {reasons}\n\
             - required_oracles: {oracles}\n\
             - critic_blocking_scope: enforce_full_sanitizer_matrix={}, enforce_adversarial_gate_redteam={}, enforce_zero_silent_p2={}, max_remediation_cycles={}",
            self.risk_tier,
            s.enforce_full_sanitizer_matrix,
            s.enforce_adversarial_gate_redteam,
            s.enforce_zero_silent_p2,
            s.max_remediation_cycles
        )
    }
}

/// Whether `role_kind` receives the shared Chisel `verification_contract` block.
pub fn role_gets_verification_contract(kind: &str) -> bool {
    matches!(
        kind,
        "builder" | "runner" | "finisher" | "critic" | "reviewer" | "review"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_ledger_enforces_exact_five_states_and_single_line_caps() {
        for (raw, want) in [
            ("PASS", Some(ToolStatus::Pass)),
            ("FAIL", Some(ToolStatus::Fail)),
            ("NOT_INSTALLED", Some(ToolStatus::NotInstalled)),
            ("UNSUPPORTED_ENV", Some(ToolStatus::UnsupportedEnv)),
            ("NOT_RUN", Some(ToolStatus::NotRun)),
            ("pass", None),
            ("WARN", None),
            ("", None),
        ] {
            assert_eq!(ToolStatus::parse(raw), want, "{raw}");
        }
        let e = ToolLedgerEntry::new("stele\ncontext", ToolStatus::Pass, &"x".repeat(400));
        assert_eq!(e.tool, "stele context");
        assert!(e.evidence.chars().count() <= LEDGER_EVIDENCE_MAX);
        assert!(e.evidence.ends_with("..."));
        let v = e.to_value();
        assert_eq!(v.get("status").and_then(Value::as_str), Some("PASS"));
    }

    #[test]
    fn verification_contract_parses_and_renders_identically() {
        let raw = mh_json::parse(
            r#"{
                "risk_tier": "R2",
                "elevation_reasons": ["critical path match: src/auth/jwt.rs"],
                "verification_contract": {
                    "risk_tier": "R2",
                    "elevation_reasons": ["critical path match: src/auth/jwt.rs"],
                    "required_oracles": ["cargo test", "diff_suppression_guard", "probatio_mutate_diff"],
                    "critic_blocking_scope": {
                        "enforce_full_sanitizer_matrix": true,
                        "enforce_adversarial_gate_redteam": true,
                        "enforce_zero_silent_p2": true,
                        "max_remediation_cycles": 2
                    }
                }
            }"#,
        )
        .unwrap();
        let vc = VerificationContract::from_value(&raw).expect("parsed");
        assert_eq!(vc.risk_tier, "R2");
        assert_eq!(vc.required_oracles.len(), 3);
        assert!(vc.critic_blocking_scope.enforce_adversarial_gate_redteam);
        let block = vc.render_card_block();
        assert!(block.contains("## Verification Contract (Chisel)"));
        assert!(block.contains("risk_tier: R2"));
        assert!(block.contains("probatio_mutate_diff"));
        assert!(block.contains("max_remediation_cycles=2"));
        // Reject invalid tier fail-closed.
        let bad = mh_json::parse(r#"{"risk_tier":"R9"}"#).unwrap();
        assert!(VerificationContract::from_value(&bad).is_none());
    }
}
