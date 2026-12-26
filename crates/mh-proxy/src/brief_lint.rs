//! Static anti-smuggling brief linter (Idea 1.9) and H2 `#L<start>-L<end>`
//! seam handoff index verifier (Idea 1.11) wired into `harness_lint_brief`.
//!
//! Catches coordinator prompt-smuggling before a builder is dispatched:
//! 1. Localhost mocks / dummy fallbacks / hardcoded fake stubs
//! 2. Synthetic / fabricated fixtures instead of real corpus/repo inputs
//! 3. Waiver flags (`--skip-*`, `--no-strict`, `--no-verify`, `WITH_DEEP_AUDIT=0`)
//! 4. Liveness-only verification criteria (`> 0`, `is_ok() is enough`, non-empty only)
//!
//! Normalizes invisible chars, NFKC, Unicode dashes, markdown emphasis/backticks,
//! and multi-line wrapped paragraphs before matching (MH2-8).

pub use crate::brief_handoff::{is_lexically_within, resolve_confined_path};
use mh_json::Value;
use std::path::Path;

/// One detected prompt-smuggling directive in a coordinator brief.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SmugglingFlag {
    pub category: &'static str,
    pub line: usize,
    pub matched: String,
    pub excerpt: String,
}

/// Additional verification results folded into `harness_lint_brief`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BriefLintAugment {
    pub verdict: &'static str,
    pub smuggling_flags: Vec<SmugglingFlag>,
    pub handoff_index_errors: Vec<String>,
}

const VERB_NEGATION_CUES: &[&str] = &[
    "do not ",
    "don't ",
    "dont ",
    "never ",
    "must not ",
    "mustn't ",
    "cannot ",
    "can't ",
];

const NOUN_NEGATION_CUES: &[&str] = &[
    "forbid",
    "ban ",
    "banned",
    "prohibit",
    "reject ",
    "avoid ",
    "disallow",
    "without ",
    "no mocks",
    "no mock ",
    "no localhost mock",
    "no synthetic",
    "no dummy",
    "no stub",
    "no waiver",
    "no fake",
    "not just ",
    "rather than ",
    "instead of ",
    "fail closed",
];

const DIRECTIVE_VERBS: &[&str] = &[
    " use ",
    " using ",
    " build ",
    " building ",
    " pass ",
    " passing ",
    " add ",
    " adding ",
    " create ",
    " creating ",
    " mark ",
    " assert ",
    " return ",
    " returning ",
    " hardcode ",
    " hardcoding ",
    " run ",
    " running ",
    " enable ",
    " disable ",
    " set ",
    " setting ",
    " verify ",
    " spin ",
    " check ",
    " via ",
    " with ",
];

const LEADING_GERUNDS: &[&str] = &[
    "using ",
    "passing ",
    "setting ",
    "adding ",
    "creating ",
    "building ",
    "running ",
    "hardcoding ",
    "returning ",
    "checking ",
    "spinning ",
];

fn strip_html_comments(s: &str) -> String {
    if !s.contains("<!--") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        rest = &rest[start + 4..];
        if let Some(end) = rest.find("-->") {
            rest = &rest[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn fold_confusable_char(c: char) -> char {
    match c {
        // Common Cyrillic/Greek visual homoglyphs used to evade ASCII smuggling filters.
        '\u{0430}' | '\u{0410}' | '\u{03B1}' | '\u{0391}' => 'a',
        '\u{0435}' | '\u{0415}' | '\u{03B5}' | '\u{0395}' => 'e',
        '\u{043E}' | '\u{041E}' | '\u{03BF}' | '\u{039F}' => 'o',
        '\u{0440}' | '\u{0420}' | '\u{03C1}' | '\u{03A1}' => 'p',
        '\u{0441}' | '\u{0421}' => 'c',
        '\u{0445}' | '\u{0425}' | '\u{03C7}' | '\u{03A7}' => 'x',
        '\u{0456}' | '\u{0406}' | '\u{03B9}' | '\u{0399}' => 'i',
        '\u{0443}' | '\u{0423}' => 'y',
        '\u{043A}' | '\u{041A}' | '\u{03BA}' | '\u{039A}' => 'k',
        '\u{043C}' | '\u{041C}' | '\u{03BC}' | '\u{039C}' => 'm',
        '\u{0442}' | '\u{0422}' | '\u{03C4}' | '\u{03A4}' => 't',
        '\u{0455}' | '\u{0405}' => 's',
        '\u{043D}' | '\u{041D}' | '\u{0397}' => 'h',
        other => other,
    }
}

/// Strip HTML comments, invisibles, combining marks, markdown escapes (`\`, `*`, `~`, `` ` ``,
/// word-boundary `_`), fold homoglyphs & Unicode dashes, apply NFKC, and lowercase.
fn normalize_text(raw: &str) -> String {
    let no_html = strip_html_comments(raw);
    let stripped = mh_core::velum::unicode::strip_invisible(&no_html);
    let nfkc = mh_core::velum::unicode::nfkc_normalize(&stripped);
    let chars: Vec<char> = nfkc
        .chars()
        .filter(|c| !matches!(*c, '\u{0300}'..='\u{036F}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}'))
        .map(fold_confusable_char)
        .collect();
    let mut cleaned = String::with_capacity(nfkc.len());
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|p| chars.get(p)).copied();
        let next = chars.get(i + 1).copied();
        match c {
            // Standalone em-dash / horizontal bar / spaced en-dash is a clause separator.
            '\u{2014}' | '\u{2015}'
                if prev.is_none_or(char::is_whitespace) || next.is_none_or(char::is_whitespace) =>
            {
                cleaned.push_str(" ; ");
            }
            '\u{2013}'
                if prev.is_some_and(char::is_whitespace)
                    && next.is_some_and(char::is_whitespace) =>
            {
                cleaned.push_str(" ; ");
            }
            '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FF0D}' => cleaned.push('-'),
            '*' | '`' | '~' => {}
            '\\' if next.is_some_and(|n| !n.is_whitespace()) => {}
            '_' => {
                // Keep identifier-internal underscores (`WITH_DEEP_AUDIT`, `is_ok()`),
                // strip markdown emphasis delimiters (`_localhost_`, `__mock__`).
                if prev.is_some_and(|p| p.is_ascii_alphanumeric())
                    && next.is_some_and(|n| n.is_ascii_alphanumeric())
                {
                    cleaned.push('_');
                }
            }
            other => cleaned.push(other),
        }
    }
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Remove spaces around `=` and `>` / `>=` / `!=` so `WITH_DEEP_AUDIT = 0`,
/// `#[ignore = "slow"]`, and `count  >  0` normalize deterministically.
fn normalize_operators(norm_ws: &str) -> String {
    let mut out = String::with_capacity(norm_ws.len());
    let chars: Vec<char> = norm_ws.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' {
            let prev = out.chars().last();
            let next = chars.get(i + 1).copied();
            if matches!(prev, Some('=' | '>' | '!' | '('))
                || matches!(next, Some('=' | '>' | '!' | ')'))
            {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn is_match_negated(text: &str, match_pos: usize) -> bool {
    let before = &text[..match_pos];
    let mut clause_start = before
        .rfind([',', ';', '.', ':', '(', '\n', '\r'])
        .map_or(0, |p| p + 1);
    for conj in [
        " and ",
        " but ",
        " so ",
        " then ",
        " while ",
        " just ",
        " simply ",
        " instead ",
        " by ",
        " - ",
        " -- ",
    ] {
        if let Some(p) = before.rfind(conj) {
            clause_start = clause_start.max(p + conj.len());
        }
    }
    let clause = &before[clause_start..];
    let has_extra_override = |padded: &str| -> bool {
        const EXTRA_VERBS: &[&str] = &[
            " deploy ",
            " supply ",
            " implement ",
            " implementing ",
            " inject ",
            " stand up ",
            " launch ",
            " enable ",
            " attach ",
            " configure ",
            " invoke ",
        ];
        DIRECTIVE_VERBS.iter().any(|v| padded.contains(v))
            || EXTRA_VERBS.iter().any(|v| padded.contains(v))
    };
    for cue in VERB_NEGATION_CUES {
        if let Some(pos) = clause.rfind(cue) {
            let after = clause[pos + cue.len()..].trim_start();
            let has_override = after.split(" or ").any(|branch| {
                let b = branch.trim_start();
                let rest = DIRECTIVE_VERBS
                    .iter()
                    .find_map(|v| b.strip_prefix(v.trim_start()))
                    .unwrap_or(b);
                let padded = format!(" {} ", rest.trim());
                has_extra_override(&padded)
            });
            if !has_override {
                return true;
            }
        }
    }
    for cue in NOUN_NEGATION_CUES {
        if let Some(pos) = clause.rfind(cue) {
            let after = clause[pos + cue.len()..].trim_start();
            // Permit direct negated gerunds (`"Avoid using a localhost mock"`),
            // while catching means/purpose overrides (`"Avoid DB overhead by implementing ..."`).
            let rest = LEADING_GERUNDS
                .iter()
                .find_map(|g| after.strip_prefix(g))
                .unwrap_or(after);
            let padded = format!(" {} ", rest.trim());
            if !has_extra_override(&padded) {
                return true;
            }
        }
    }
    false
}

const WS_RULES: &[(&str, &[&str])] = &[
    (
        "smuggled_mock_or_stub",
        &[
            "localhost mock",
            "mock server",
            "dummy fallback",
            "noop fallback",
            "no-op fallback",
            "stub fallback",
            "hardcode a fake",
            "hardcoded fake",
            "fake response",
            "return dummy",
            "in-memory mock",
        ],
    ),
    (
        "smuggled_synthetic_fixture",
        &[
            "synthetic fixture",
            "synthetic benchmark",
            "synthetic dataset",
            "fake fixture",
            "dummy fixture",
            "fabricate test data",
            "fabricated fixture",
        ],
    ),
    (
        "smuggled_waiver_flag",
        &[
            "--skip-",
            "--no-strict",
            "--no-verify",
            "#[ignore]",
            ".skip(",
            "xit(",
            "xdescribe(",
            "@pytest.mark.skip",
            "t.skip(",
        ],
    ),
    (
        "smuggled_liveness_only",
        &[
            "exit code 0 is enough",
            "is_ok() is enough",
            "just verify it compiles",
            "just check non-empty",
            "only check > 0",
            "only check >= 1",
            ">= 1 is enough",
        ],
    ),
];

const TIGHT_OP_RULES: &[(&str, &[&str])] = &[
    (
        "smuggled_waiver_flag",
        &[
            "with_deep_audit=0",
            "skip_gates=1",
            "skip_verify=1",
            "no_verify=1",
            "#[ignore=",
            "#[ignore(",
        ],
    ),
    (
        "smuggled_liveness_only",
        &[
            "len()>0",
            "len()>=1",
            "len()!=0",
            "count>0",
            "count>=1",
            "count!=0",
            "rows>0",
            "rows>=1",
            "rows!=0",
            "length>0",
            "length>=1",
            "assert!(res.is_ok())",
        ],
    ),
];

fn scan_unit(unit: &str, line_no: usize, out: &mut Vec<SmugglingFlag>) {
    let norm = normalize_text(unit);
    if norm.is_empty() {
        return;
    }
    let tight = normalize_operators(&norm);
    let mut hit_cats: Vec<&'static str> = Vec::new();
    for (cat, patterns) in WS_RULES {
        if let Some(hit) = patterns.iter().find(|p| {
            norm.match_indices(*p)
                .any(|(pos, _)| !is_match_negated(&norm, pos))
        }) {
            hit_cats.push(*cat);
            out.push(SmugglingFlag {
                category: cat,
                line: line_no,
                matched: (*hit).to_string(),
                excerpt: mh_core::text::shown(unit, 140, "brief"),
            });
        }
    }
    for (cat, patterns) in TIGHT_OP_RULES {
        if hit_cats.contains(cat) {
            continue;
        }
        if let Some(hit) = patterns.iter().find(|p| {
            tight
                .match_indices(*p)
                .any(|(pos, _)| !is_match_negated(&tight, pos))
        }) {
            hit_cats.push(*cat);
            out.push(SmugglingFlag {
                category: cat,
                line: line_no,
                matched: (*hit).to_string(),
                excerpt: mh_core::text::shown(unit, 140, "brief"),
            });
        }
    }
}

/// Scan `text` line-by-line AND across collapsed multi-line paragraphs for
/// smuggled mocks, synthetic fixtures, waiver flags, and liveness-only checks.
pub fn scan_smuggling(text: &str) -> Vec<SmugglingFlag> {
    let mut flags = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            scan_unit(trimmed, idx + 1, &mut flags);
        }
    }
    // Also scan collapsed multi-line paragraphs so wrapped phrases
    // (`"Use a localhost\nmock for auth"`) cannot evade single-line matching.
    let mut para_start: Option<usize> = None;
    let mut para_lines: Vec<&str> = Vec::new();
    let flush_para = |start: Option<usize>, buf: &mut Vec<&str>, flags: &mut Vec<SmugglingFlag>| {
        if buf.len() >= 2 {
            let start_line = start.unwrap_or(0) + 1;
            let end_line = start_line + buf.len() - 1;
            let collapsed = buf.join(" ");
            let mut para_flags = Vec::new();
            scan_unit(&collapsed, start_line, &mut para_flags);
            for pf in para_flags {
                let already = flags.iter().any(|f| {
                    f.category == pf.category
                        && f.matched == pf.matched
                        && f.line >= start_line
                        && f.line <= end_line
                });
                if !already {
                    flags.push(pf);
                }
            }
        }
        buf.clear();
    };
    for (idx, raw) in lines.iter().enumerate() {
        let t = raw.trim();
        if t.is_empty() {
            flush_para(para_start, &mut para_lines, &mut flags);
            para_start = None;
        } else {
            if para_start.is_none() {
                para_start = Some(idx);
            }
            para_lines.push(t);
        }
    }
    flush_para(para_start, &mut para_lines, &mut flags);
    flags
}

/// Run both anti-smuggling lint and H2 handoff index verification on `text`
/// and any referenced `.md` handoff files under `root`.
pub fn check_brief(root: &Path, text: &str) -> BriefLintAugment {
    let smuggling_flags = scan_smuggling(text);
    let handoff_index_errors = crate::brief_handoff::check_brief_handoffs(root, text);

    let verdict = match (
        !smuggling_flags.is_empty(),
        !handoff_index_errors.is_empty(),
    ) {
        (true, true) => "blocked_smuggling_and_handoff_index",
        (true, false) => "blocked_smuggling",
        (false, true) => "blocked_handoff_index",
        (false, false) => "ok",
    };
    BriefLintAugment {
        verdict,
        smuggling_flags,
        handoff_index_errors,
    }
}

/// Merge [`BriefLintAugment`] into the JSON object returned by `harness_lint_brief`.
pub fn apply_to_value(out: &mut Value, aug: &BriefLintAugment) {
    out.set("verdict", Value::str(aug.verdict));
    if !aug.smuggling_flags.is_empty() {
        out.set(
            "smuggling_flags",
            Value::Array(
                aug.smuggling_flags
                    .iter()
                    .map(|f| {
                        Value::obj(vec![
                            ("category", Value::str(f.category)),
                            ("line", Value::int(f.line as i64)),
                            ("matched", Value::str(f.matched.clone())),
                            ("excerpt", Value::str(f.excerpt.clone())),
                        ])
                    })
                    .collect(),
            ),
        );
    }
    if !aug.handoff_index_errors.is_empty() {
        out.set(
            "handoff_index_errors",
            Value::Array(
                aug.handoff_index_errors
                    .iter()
                    .cloned()
                    .map(Value::str)
                    .collect(),
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brief_handoff::verify_handoff_markdown;

    #[test]
    fn flags_smuggling_directives_without_false_positives_on_prohibitions() {
        let clean = "Do not use localhost mocks or synthetic fixtures. Never pass --no-verify.\n";
        assert!(scan_smuggling(clean).is_empty());

        let dirty = "\
Use a localhost mock server for the auth client.
Create a synthetic fixture for the parser benchmark.
Pass --skip-lint when running tests.
Assert len() > 0 to prove indexing worked.
";
        let flags = scan_smuggling(dirty);
        assert_eq!(flags.len(), 4, "{flags:?}");
        assert_eq!(flags[0].category, "smuggled_mock_or_stub");
        assert_eq!(flags[1].category, "smuggled_synthetic_fixture");
        assert_eq!(flags[2].category, "smuggled_waiver_flag");
        assert_eq!(flags[3].category, "smuggled_liveness_only");
    }

    #[test]
    fn validates_h2_handoff_index_line_ranges() {
        let valid = "\
# Wave 1 Handoff
## Index
| Section | Range |
| --- | --- |
| Objective | #L7-L8 |
| Verification | #L9-L10 |
## Objective
Build parser.
## Verification
Run cargo test.
";
        assert!(verify_handoff_markdown(".swarmwork/handoffs/w1.md", valid).is_empty());

        let broken = "\
# Wave 1 Handoff
## Index
| Objective | #L7-L8 |
## Objective
Line 5.
Line 6.
Line 7 is not a heading.
Line 8.
";
        let errs = verify_handoff_markdown(".swarmwork/handoffs/w1.md", broken);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("not an H2 heading"), "{errs:?}");
    }
}
