//! One hint at an agent's first edit of a session (`brief.first_edit_hint`).
//!
//! The routes table is shown once, at session start, hours before the
//! moment it would help. Right after the first edit-tool call
//! (`brief.edit_tools`) the agent is told, once, the three questions that
//! moment raises: which tests to run, who breaks, would a test notice. The
//! text is the `first-edit` template (`templates.texts`, the user's own
//! layer, else the built-in one), with lines naming a tool that is off left
//! out. Agents with a role card already carry these moments and are not
//! told twice: only the main agent and sub-agents whose role is `general`.
//!
//! The stamp `<state>/<session>-<agent or main>.edit` marks the hint as
//! given (or as having nothing to say). A call that is not an edit costs
//! nothing; a later edit costs one file check.

use mh_core::config::{placeholders, TEMPLATE_VARS};
use mh_core::Config;
use mh_json::Value;
use std::path::{Path, PathBuf};

/// The template kind of the hint.
pub const KIND: &str = "first-edit";

fn clean(s: &str) -> String {
    s.chars()
        .take(100)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The stamp file of one agent (`agent` empty: the main agent).
pub fn stamp_file(state: &Path, session: &str, agent: &str) -> PathBuf {
    let who = if agent.is_empty() { "main" } else { agent };
    state.join(format!("{}-{}.edit", clean(session), clean(who)))
}

/// The hint's text for this config, or `None` when no line naming a tool
/// that is on is left (no backend for it is configured, or all are off).
pub fn text(cfg: &Config, harness: Option<&Path>) -> Option<String> {
    let lines = match cfg.templates.texts.get(KIND) {
        Some(l) => l.clone(),
        None => Config::builtin().templates.texts.get(KIND)?.clone(),
    };
    // The lists the MCP server saved show a tool off through its group.
    let on = |t: &str| crate::start::tool_on_in(cfg, harness, t);
    let names_a_tool_that_is_on = lines.iter().any(|l| {
        let tools: Vec<&str> = placeholders(l)
            .into_iter()
            .filter(|p| !TEMPLATE_VARS.contains(p))
            .collect();
        !tools.is_empty() && tools.iter().all(|t| on(t))
    });
    if !names_a_tool_that_is_on {
        return None;
    }
    let mut t = cfg.templates.clone();
    t.texts.clear();
    t.texts.insert(KIND.to_string(), lines);
    let (filled, named) = t.fill_named(KIND, &on).ok()?;
    let hidden = cfg
        .unlisted_line(&named)
        .map(|l| format!("\n{l}"))
        .unwrap_or_default();
    Some(format!(
        "Mem-Harness (once, after your first edit):\n{filled}{hidden}"
    ))
}

/// PostToolUse: the hint, when this call is the agent's first edit of the
/// session and the agent should get it.
pub fn after_tool(cfg: &Config, state: &Path, harness: Option<&Path>, v: &Value) -> Option<String> {
    if !cfg.brief.first_edit_hint {
        return None;
    }
    let field = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").trim();
    let tool = field("tool_name");
    if !cfg.brief.edit_tools.iter().any(|t| t == tool) {
        return None;
    }
    let (session, agent) = (field("session_id"), field("agent_id"));
    if session.is_empty() {
        return None;
    }
    // A sub-agent with a role card has these moments in it already.
    if !agent.is_empty() {
        if let Some(kind) = cfg.templates.role_for(field("agent_type")) {
            if kind != "general" {
                return None;
            }
        }
    }
    let stamp = stamp_file(state, session, agent);
    if stamp.exists() {
        return None;
    }
    if std::fs::write(&stamp, "1").is_err() {
        let _ = std::fs::create_dir_all(state);
        if std::fs::write(&stamp, "1").is_err() {
            // Without the stamp it would be said at every edit.
            return None;
        }
    }
    text(cfg, harness)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(tool: &str, agent: &str, kind: &str) -> Value {
        let mut v = Value::obj(vec![
            ("session_id", Value::str("s1")),
            ("tool_name", Value::str(tool)),
        ]);
        if !agent.is_empty() {
            v.set("agent_id", Value::str(agent));
            v.set("agent_type", Value::str(kind));
        }
        v
    }

    fn state(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mh-edit-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn the_first_edit_gets_the_hint_once_per_agent() {
        let cfg = Config::builtin();
        let st = state("once");
        assert!(after_tool(&cfg, &st, None, &input("Read", "", "")).is_none());
        let t = after_tool(&cfg, &st, None, &input("Edit", "", "")).unwrap();
        assert!(
            t.starts_with("Mem-Harness (once, after your first edit):\n"),
            "{t}"
        );
        for tool in [
            "chisel_diff_impact",
            "wikifier_get_dependents",
            "stele_impact_radius",
            "probatio_mutate_diff",
            "estimate",
        ] {
            assert!(t.contains(tool), "{tool}: {t}");
        }
        assert!(t.len() < 400, "{} chars: {t}", t.len());
        assert!(!t.contains('{'), "{t}");
        assert!(after_tool(&cfg, &st, None, &input("Write", "", "")).is_none());
        // Another agent of the session has its own first edit.
        assert!(after_tool(&cfg, &st, None, &input("Write", "a1", "Explore")).is_some());
        assert!(after_tool(&cfg, &st, None, &input("Edit", "a1", "Explore")).is_none());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn agents_with_a_role_card_are_not_told_twice() {
        let mut cfg = Config::builtin();
        let st = state("role");
        assert!(after_tool(&cfg, &st, None, &input("Edit", "b1", "mesh-builder")).is_none());
        assert!(after_tool(&cfg, &st, None, &input("Edit", "r1", "code-reviewer")).is_none());
        assert!(after_tool(&cfg, &st, None, &input("Edit", "g1", "general-purpose")).is_some());
        // A type mapped to the general card is told; one mapped away is not.
        cfg.templates
            .roles
            .insert("general-purpose".into(), "finisher".into());
        assert!(after_tool(&cfg, &st, None, &input("Edit", "g2", "general-purpose")).is_none());
        let _ = std::fs::remove_dir_all(&st);
    }

    #[test]
    fn the_switch_and_the_users_text_decide() {
        let mut cfg = Config::builtin();
        let st = state("off");
        cfg.brief.first_edit_hint = false;
        assert!(after_tool(&cfg, &st, None, &input("Edit", "", "")).is_none());
        assert!(!stamp_file(&st, "s1", "").exists());
        cfg.brief.first_edit_hint = true;
        cfg.templates.texts.insert(
            KIND.into(),
            vec!["- tests for this change: {chisel_diff_impact}".into()],
        );
        let t = after_tool(&cfg, &st, None, &input("Edit", "", "")).unwrap();
        assert!(
            t.ends_with("\n- tests for this change: chisel_diff_impact"),
            "{t}"
        );
        // A config without the kind gets the built-in text.
        cfg.templates.texts.remove(KIND);
        assert!(text(&cfg, None).unwrap().contains("probatio_mutate_diff"));
        let _ = std::fs::remove_dir_all(&st);
    }

    /// With a short list, the hint ends with the tools it hides and how
    /// to reach them.
    #[test]
    fn the_hint_says_how_to_reach_tools_the_short_list_hides() {
        let mut cfg = Config::builtin();
        assert!(!text(&cfg, None).unwrap().contains("harness_call"));
        cfg.listed_tools = Some(vec!["chisel_diff_impact".into(), "stele_*".into()]);
        let t = text(&cfg, None).unwrap();
        assert!(
            t.ends_with("\nNot in your tool list, so run them through harness_call {tool, arguments}: wikifier_get_dependents, probatio_mutate_diff."),
            "{t}"
        );
    }

    #[test]
    fn only_tools_that_are_on_are_named_and_none_means_no_hint() {
        let mut cfg = Config::builtin();
        cfg.backends.retain(|b| b.name != "probatio");
        let t = text(&cfg, None).unwrap();
        assert!(
            !t.contains("probatio") && t.contains("chisel_diff_impact"),
            "{t}"
        );
        let chisel = cfg
            .backends
            .iter_mut()
            .find(|b| b.name == "chisel")
            .unwrap();
        chisel.disable.push(mh_core::config::Trim {
            what: "diff_impact".into(),
            why: "test".into(),
        });
        let t = text(&cfg, None).unwrap();
        assert!(!t.contains("chisel"), "{t}");
        // Off through a group: the server's saved list leaves it out.
        let h = state("group");
        let d = cfg.disabled_in("wikifier");
        mh_core::offered::save(&h, "wikifier", &d, &["wikifier_why_file".to_string()]).unwrap();
        assert!(text(&cfg, Some(&h)).is_none());
        assert!(text(&cfg, None).unwrap().contains("wikifier"));
        let _ = std::fs::remove_dir_all(&h);
        cfg.backends
            .retain(|b| !["wikifier", "stele", "chisel"].contains(&b.name.as_str()));
        assert!(text(&cfg, None).is_none());
        let st = state("none");
        assert!(after_tool(&cfg, &st, None, &input("Edit", "", "")).is_none());
        let _ = std::fs::remove_dir_all(&st);
    }
}
