//! Parsing Chisel `diff_impact` answers (current shape and 0.28 backward compat)
//! and verifying reported suppressions against the real `git diff base head`.

use super::Hit;
use mh_json::Value;
use std::collections::BTreeMap;

/// What a `diff_impact` answer reports, sorted into what may turn a
/// verdict red and what may not.
#[derive(Debug, Default, PartialEq)]
pub struct Reported {
    /// Suppressions that count once `git diff` shows the diff adds them.
    pub red: Vec<Hit>,
    /// Chisel 0.28 only: an `#[allow(` whose attribute does not end on its
    /// line, so its reason (if any) is on a later line of the diff.
    pub open_allows: Vec<Hit>,
    /// Allows that carry a reason: never red.
    pub with_reason: u64,
    /// Chisel 0.28 only: `.skip(` on something that is no test builder.
    pub not_suppressions: u64,
}

fn body_of(p: &Value) -> &Value {
    p.get("result")
        .filter(|r| r.as_object().is_some())
        .unwrap_or(p)
}

pub(crate) fn field<'a>(p: &'a Value, key: &str) -> Option<&'a Value> {
    p.get(key).or_else(|| body_of(p).get(key))
}

/// Whether `text` carries a lint attribute's reason (`reason = "..."`).
pub(crate) fn has_reason(text: &str) -> bool {
    text.match_indices("reason").any(|(i, _)| {
        let before_ok = text[..i]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let rest = text[i + "reason".len()..].trim_start();
        before_ok && rest.starts_with('=') && !rest.starts_with("==")
    })
}

/// Names whose `.skip(` skips a test. Anything else before `.skip(` (an
/// iterator, a parser, a reader) skips items, not tests.
const TEST_BUILDERS: &[&str] = &[
    "it", "test", "describe", "context", "suite", "specify", "pytest", "unittest", "this", "QUnit",
];

fn test_builder_skip(text: &str) -> bool {
    text.match_indices(".skip(").any(|(i, _)| {
        let name: String = text[..i]
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        TEST_BUILDERS.contains(&name.as_str())
    })
}

/// Sort a `diff_impact` answer's entries. `None` when the answer has no
/// `suppressions` array: it read no diff (an error, an empty store).
pub fn reported(payload: &Value) -> Option<Reported> {
    let list = field(payload, "suppressions")?.as_array()?;
    let mut rep = Reported {
        with_reason: field(payload, "allows_with_reason_total")
            .and_then(Value::as_i64)
            .or_else(|| {
                field(payload, "allows_with_reason")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as i64)
            })
            .unwrap_or(0)
            .max(0) as u64,
        ..Reported::default()
    };
    for e in list {
        let Some(file) = e.get("file").and_then(Value::as_str) else {
            continue;
        };
        let file = file.trim().replace('\\', "/");
        let line = e.get("line").and_then(Value::as_i64).unwrap_or(0).max(0) as u64;
        if file.is_empty() || line == 0 {
            continue;
        }
        let hit = |kind: &str, text: &str| Hit {
            file: file.clone(),
            line,
            kind: kind.to_string(),
            text: text.to_string(),
        };
        if let Some(text) = e.get("text").and_then(Value::as_str) {
            let kind = e
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("suppression");
            rep.red.push(hit(kind, text));
            continue;
        }
        // Chisel 0.28 backward compatibility.
        let pattern = e.get("pattern").and_then(Value::as_str).unwrap_or("");
        let text = e.get("snippet").and_then(Value::as_str).unwrap_or("");
        match pattern {
            ".skip(" => {
                if test_builder_skip(text) {
                    rep.red.push(hit("test_skip", text));
                } else {
                    rep.not_suppressions += 1;
                }
            }
            "#[allow(" => {
                if has_reason(text) {
                    rep.with_reason += 1;
                } else if text.contains(']') {
                    rep.red.push(hit("lint_allow", text));
                } else {
                    rep.open_allows.push(hit("lint_allow", text));
                }
            }
            "#[ignore]" | "@pytest.mark.skip" | "t.Skip" => rep.red.push(hit("test_skip", text)),
            "--no-verify" => rep.red.push(hit("hook_bypass", text)),
            "gitleaks:allow" => rep.red.push(hit("secret_scan_allow", text)),
            _ => rep.red.push(hit("lint_comment", text)),
        }
    }
    Some(rep)
}

/// Whether the answer says it came from a map behind the worktree's HEAD:
/// such an answer gives no verdict.
pub fn from_old_map(payload: &Value) -> bool {
    field(payload, "behind_commits")
        .and_then(Value::as_i64)
        .is_some_and(|n| n > 0)
        || field(payload, "map_age")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        || field(payload, "stale").and_then(Value::as_bool) == Some(true)
}

fn same_text(added: &str, quoted: &str) -> bool {
    let a = added.trim();
    let q = quoted
        .trim()
        .trim_start_matches("...")
        .trim_start_matches('\u{2026}')
        .trim_end_matches("...")
        .trim_end_matches('\u{2026}')
        .trim();
    !q.is_empty() && a.contains(q)
}

/// Keep the hits `git diff base head` really adds: the same file, the same
/// line, the same text.
pub(crate) fn confirm(
    added: &BTreeMap<String, BTreeMap<u64, String>>,
    rep: &Reported,
) -> (Vec<Hit>, u64, u64) {
    let at = |h: &Hit| {
        added
            .get(&h.file)
            .and_then(|lines| lines.get(&h.line))
            .filter(|text| same_text(text, &h.text))
    };
    let mut hits: Vec<Hit> = Vec::new();
    let mut dropped = 0u64;
    let mut reasoned = 0u64;
    let push = |hits: &mut Vec<Hit>, h: &Hit, text: &str| {
        let hit = Hit {
            text: text.trim().to_string(),
            ..h.clone()
        };
        if !hits.contains(&hit) {
            hits.push(hit);
        }
    };
    for h in &rep.red {
        match at(h) {
            Some(text) => push(&mut hits, h, text),
            None => dropped += 1,
        }
    }
    for h in &rep.open_allows {
        let Some(first) = at(h) else {
            dropped += 1;
            continue;
        };
        let lines = &added[&h.file];
        let mut whole = first.clone();
        let mut closed = first.contains(']');
        let mut n = h.line + 1;
        while !closed && n <= h.line + 30 {
            let Some(next) = lines.get(&n) else { break };
            whole.push(' ');
            whole.push_str(next);
            closed = next.contains(']');
            n += 1;
        }
        if has_reason(&whole) {
            reasoned += 1;
        } else if closed {
            push(&mut hits, h, first);
        } else {
            dropped += 1;
        }
    }
    hits.sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    (hits, dropped, reasoned)
}

pub(crate) fn files_of(rep: &Reported) -> Vec<String> {
    let mut files: Vec<String> = rep
        .red
        .iter()
        .chain(&rep.open_allows)
        .map(|h| h.file.clone())
        .collect();
    files.sort();
    files.dedup();
    files
}
