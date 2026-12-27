//! The native tools that help an agent choose and brief: `harness_ask`
//! (which tool answers this question, with its schema), `harness_template`
//! (role cards and briefs with this session's tool names) and
//! `harness_lint_brief` (how much reading a brief asks for).

use mh_core::Config;
use mh_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Most tools `harness_ask` returns.
pub const ASK_MAX: usize = 3;

const STOP: &[&str] = &[
    "a", "an", "the", "is", "it", "its", "to", "of", "i", "do", "if", "this", "that", "for",
    "what", "which", "who", "how", "my", "me", "on", "in", "and", "or", "be", "can", "does", "did",
    "just", "so", "we", "you", "there", "are", "was", "were", "with", "at", "by", "from", "as",
    "need", "should", "would", "want", "use", "tool", "call", "x", "some", "any", "one", "all",
    "not",
];

/// Lower-case words without stop words, with a light stem, so "seeded
/// faults" meets "seed faults" and "tests" meets "test".
fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty() && !STOP.contains(w))
        .map(|w| {
            for suffix in ["ing", "ed", "es", "s"] {
                if w.len() > suffix.len() + 3 {
                    if let Some(stem) = w.strip_suffix(suffix) {
                        return stem.to_string();
                    }
                }
            }
            w.to_string()
        })
        .collect()
}

/// How well `query` matches one phrasing: words in common, with a bonus
/// when the whole phrasing appears in the query.
fn score(query: &[String], query_text: &str, phrase: &str) -> usize {
    let p = words(phrase);
    if p.is_empty() {
        return 0;
    }
    let common = p.iter().filter(|w| query.contains(w)).count();
    let whole = query_text.contains(&phrase.to_lowercase());
    common * 2 + if whole { 4 } else { 0 }
}

/// One tool of an answer: its name, the question it answers, its
/// description and schema; for a tool the short list leaves out
/// (`listed` false), the `harness_call` that runs it.
fn answer(name: &str, answers: &str, how: &str, def: &Value, listed: bool) -> Value {
    let mut v = Value::obj(vec![
        ("tool", Value::str(name)),
        ("answers", Value::str(answers)),
    ]);
    if !how.is_empty() {
        v.set("how", Value::str(how));
    }
    for (k, x) in [
        (
            "description",
            def.get("description").cloned().unwrap_or(Value::Null),
        ),
        (
            "inputSchema",
            def.get("inputSchema").cloned().unwrap_or(Value::Null),
        ),
    ] {
        v.set(k, x);
    }
    if !listed {
        v.set(
            "not_listed",
            Value::str(format!(
                "not in this project's list; run it with harness_call {{\"tool\": \"{name}\", \"arguments\": {{...}}}} (arguments as inputSchema says)"
            )),
        );
    }
    v
}

/// `harness_ask`: the routes that match `question` best, as up to
/// [`ASK_MAX`] tools that are on in this session, each with its
/// description and input schema, so the agent can call it at once. A
/// tool that is on but not listed (`listed` false; `listed_tools`) comes
/// with the `harness_call` that runs it, and one the question names
/// outright comes first.
pub fn ask(
    cfg: &Config,
    tools: &HashMap<String, Value>,
    listed: &dyn Fn(&str) -> bool,
    question: &str,
) -> Value {
    let hide_lead_only = mh_core::is_subagent_env();
    let reflected_question = mh_core::velum::fence::defang_stored_data(
        &mh_core::velum::fence::defang_prompt_sentinels(&mh_core::text::summary(question, 256)),
    );
    let mut out: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // An unlisted tool asked for by its name: its schema is the answer.
    for token in question.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        if out.len() >= ASK_MAX {
            break;
        }
        if hide_lead_only && mh_core::is_lead_only_tool(token) {
            continue;
        }
        let Some(def) = tools.get(token).filter(|_| !listed(token)) else {
            continue;
        };
        if seen.insert(token.to_string()) {
            out.push(answer(token, "named in the question", "", def, false));
        }
    }
    enum Candidate {
        Route(usize),
        Redirect {
            target: String,
            from: String,
            pattern: String,
        },
    }
    let q = words(question);
    let qtext = question.to_lowercase();
    let mut ranked: Vec<(usize, usize, Candidate)> = Vec::new();
    let mut matched_any = false;
    for (i, r) in cfg.routes.iter().enumerate() {
        let best = std::iter::once(&r.question)
            .chain(&r.phrases)
            .map(|p| score(&q, &qtext, p))
            .max()
            .unwrap_or(0);
        // Honor optional `do_not_use_for` + `route_to` negative triggers (IDEA-02).
        let best_neg = r
            .do_not_use_for
            .iter()
            .map(|nt| {
                let s = score(&q, &qtext, &nt.pattern);
                let exact = qtext.contains(&nt.pattern.to_lowercase());
                let p_words = words(&nt.pattern).len().max(1);
                let hit_words = words(&nt.pattern).iter().filter(|w| q.contains(w)).count();
                (s, exact, hit_words * 2 >= p_words, nt)
            })
            .max_by_key(|(s, exact, half, _)| (*exact, *half, *s));
        if let Some((neg_s, exact, half_match, nt)) = best_neg {
            if exact || (half_match && neg_s >= 4 && neg_s >= best) {
                matched_any = true;
                let target = if !nt.route_to.is_empty() {
                    nt.route_to.as_str()
                } else {
                    r.route_to.as_str()
                };
                if !target.is_empty() {
                    ranked.push((
                        neg_s,
                        i,
                        Candidate::Redirect {
                            target: target.to_string(),
                            from: r.tool.clone(),
                            pattern: nt.pattern.clone(),
                        },
                    ));
                }
                continue;
            }
        }
        if best >= 2 {
            matched_any = true;
            ranked.push((best, i, Candidate::Route(i)));
        }
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let top = ranked.first().map(|s| s.0).unwrap_or(0);
    let mut rerouted: Vec<Value> = Vec::new();
    'routes: for (s, _, cand) in &ranked {
        // Weak matches far below the best one are noise.
        if *s * 2 < top {
            break;
        }
        match cand {
            Candidate::Redirect {
                target,
                from,
                pattern,
            } => {
                if hide_lead_only
                    && (mh_core::is_lead_only_tool(target) || mh_core::is_lead_only_tool(from))
                {
                    continue;
                }
                rerouted.push(Value::obj(vec![
                    ("from", Value::str(from.clone())),
                    ("to", Value::str(target.clone())),
                    ("matched_do_not_use_for", Value::str(pattern.clone())),
                ]));
                if out.len() >= ASK_MAX {
                    continue;
                }
                let Some(def) = tools.get(target) else {
                    continue;
                };
                if !seen.insert(target.clone()) {
                    continue;
                }
                let (answers, how) = cfg
                    .routes
                    .iter()
                    .find(|r| r.tool == *target)
                    .map(|r| (r.question.clone(), r.how.as_str()))
                    .unwrap_or_else(|| (format!("rerouted from {from} ({pattern})"), ""));
                out.push(answer(target, &answers, how, def, listed(target)));
            }
            Candidate::Route(i) => {
                let r = &cfg.routes[*i];
                for name in std::iter::once(&r.tool).chain(&r.also) {
                    if out.len() >= ASK_MAX {
                        break 'routes;
                    }
                    if hide_lead_only && mh_core::is_lead_only_tool(name) {
                        continue;
                    }
                    let Some(def) = tools.get(name) else { continue };
                    if !seen.insert(name.clone()) {
                        continue;
                    }
                    let how = if *name == r.tool { r.how.as_str() } else { "" };
                    out.push(answer(name, &r.question, how, def, listed(name)));
                }
            }
        }
    }
    if out.is_empty() {
        let menu: Vec<Value> = cfg
            .routes
            .iter()
            .filter(|r| {
                !(hide_lead_only && mh_core::is_lead_only_tool(&r.tool))
                    && tools.contains_key(&r.tool)
            })
            .map(|r| Value::str(format!("{} -> {}", r.question, r.tool)))
            .collect();
        return Value::obj(vec![
            ("question", Value::str(reflected_question)),
            ("tools", Value::Array(vec![])),
            (
                "note",
                // A route matched but none of its tools is listed: its
                // backend has not started yet (a question in the server's
                // first moment, seen 8 Dec) or is off. "Ask again in other
                // words" would be wrong then. The tool is not named: one
                // that is off is never offered.
                Value::str(if !matched_any {
                    "no route matched; ask again in other words, or pick from these"
                } else {
                    "a route matched, but its tool is not loaded: the backend is still starting or is switched off; call harness_status, then ask again, or pick from these"
                }),
            ),
            ("routes", Value::Array(menu)),
        ]);
    }
    let mut res = Value::obj(vec![
        ("question", Value::str(reflected_question)),
        ("tools", Value::Array(out)),
    ]);
    if !rerouted.is_empty() {
        res.set("rerouted", Value::Array(rerouted));
    }
    res
}

/// `harness_template`: the text of `kind` with tool names filled in,
/// composed with optional Relatum `<id>#<slug>` DomainPack IDs and an
/// optional shared Chisel `verification_contract` (Contract 5). A line
/// naming a tool that is not on in this session is left out; with a short
/// list (`listed_tools`) a last line names hidden tools via `harness_call`.
pub fn template_composed(
    cfg: &Config,
    on: &dyn Fn(&str) -> bool,
    kind: &str,
    domain_packs: &[String],
    contract: Option<&mh_core::contract::VerificationContract>,
) -> Result<String, String> {
    let (text, named) = cfg.templates.compose_named(
        kind,
        on,
        domain_packs,
        contract,
        cfg.brief.coordinator_non_ic,
    )?;
    Ok(match cfg.unlisted_line(&named) {
        Some(line) => format!("{text}\n{line}"),
        None => text,
    })
}

#[cfg(test)]
fn template(cfg: &Config, on: &dyn Fn(&str) -> bool, kind: &str) -> Result<String, String> {
    template_composed(cfg, on, kind, &[], None)
}

fn group(n: u64) -> String {
    mh_core::config::group_digits(n)
}

/// Bytes per token in the estimate: about right for code and English prose.
pub const BYTES_PER_TOKEN: u64 = 4;
/// Most distinct files a brief is checked for.
const LINT_MAX_FILES: usize = 500;
/// Files larger than this are counted whole, without reading their lines.
const LINT_READ_MAX: u64 = 32 << 20;

/// One file a brief names.
struct Named {
    shown: String,
    path: PathBuf,
    /// Line ranges (1-based, inclusive); empty means the whole file.
    ranges: Vec<(usize, usize)>,
    whole: bool,
}

enum RangeSpec {
    None,
    Valid(usize, usize),
    Invalid(String),
}

/// Split `token` into a path and an optional line range:
/// `a.rs:12`, `a.rs:12-40`, `a.rs#L12-L40`, `a.rs:12:5`.
/// Flags zero, negative (`#L-5-L-1`), or inverted (`#L999-L1`) ranges.
fn split_range(token: &str) -> (&str, RangeSpec) {
    let parse_spec = |spec: &str| -> Option<RangeSpec> {
        let trimmed = spec.split(':').next().unwrap_or(spec);
        let looks_line = trimmed.starts_with('L')
            || trimmed
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_digit() || *b == b'-');
        if !looks_line {
            return None;
        }
        let body = trimmed.strip_prefix('L').unwrap_or(trimmed);
        if body.starts_with('-') {
            return Some(RangeSpec::Invalid(format!("negative line range `{token}`")));
        }
        if let Some((a_raw, b_raw)) = body.split_once('-') {
            let b_clean = b_raw.strip_prefix('L').unwrap_or(b_raw);
            if b_clean.starts_with('-') {
                return Some(RangeSpec::Invalid(format!("negative line range `{token}`")));
            }
            let a = a_raw.parse::<usize>().ok()?;
            let b = b_clean.parse::<usize>().ok()?;
            if a == 0 || b == 0 || a > b {
                return Some(RangeSpec::Invalid(format!(
                    "invalid or inverted line range `{token}` (start {a} > end {b} or zero)"
                )));
            }
            return Some(RangeSpec::Valid(a, b));
        }
        let n = body.parse::<usize>().ok()?;
        if n == 0 {
            return Some(RangeSpec::Invalid(format!("zero line number in `{token}`")));
        }
        Some(RangeSpec::Valid(n, n))
    };
    if let Some((p, spec)) = token.split_once('#') {
        if let Some(r) = parse_spec(spec) {
            return (p, r);
        }
        return (p, RangeSpec::None);
    }
    // The first ':' followed by a digit or '-<digit>' starts the range (not a drive letter).
    let bytes = token.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        let starts_range = *b == b':'
            && i > 1
            && (bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
                || (bytes.get(i + 1) == Some(&b'-')
                    && bytes.get(i + 2).is_some_and(u8::is_ascii_digit)));
        if starts_range {
            if let Some(r) = parse_spec(&token[i + 1..]) {
                return (&token[..i], r);
            }
        }
    }
    (token, RangeSpec::None)
}

fn looks_like_path(p: &str) -> bool {
    if p.len() < 3 || p.contains("://") {
        return false;
    }
    if p.contains('/') || p.contains('\\') {
        return true;
    }
    match p.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && stem.chars().any(|c| c.is_ascii_alphabetic())
                && (1..=8).contains(&ext.len())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

/// Bytes of lines `ranges` of the file at `path` (1-based, inclusive).
fn range_bytes(path: &Path, ranges: &[(usize, usize)]) -> Option<u64> {
    let text = std::fs::read(path).ok()?;
    let mut total = 0u64;
    for (n, line) in text.split(|b| *b == b'\n').enumerate() {
        let n = n + 1;
        if ranges.iter().any(|(a, b)| n >= *a.min(b) && n <= *a.max(b)) {
            total += line.len() as u64 + 1;
        }
    }
    Some(total)
}

/// `harness_lint_brief`: the files a brief names (with line ranges where
/// given), their size on disk, and the reading that adds up to.
pub fn lint_brief(cfg: &Config, root: &Path, text: &str) -> Value {
    let mut named: Vec<Named> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut folders: Vec<String> = Vec::new();
    let mut invalid_ranges: Vec<String> = Vec::new();
    let seps = |c: char| c.is_whitespace() || "`'\"()[]<>,;{}|*".contains(c);
    for raw in text.split(seps) {
        let token = raw.trim_end_matches(['.', ':']);
        let (p, range_spec) = split_range(token);
        let p = p.trim_end_matches(['.', ':']);
        if let RangeSpec::Invalid(msg) = range_spec {
            if !invalid_ranges.contains(&msg) {
                invalid_ranges.push(msg);
            }
            continue;
        }
        if !looks_like_path(p) {
            continue;
        }
        let range = match range_spec {
            RangeSpec::None => None,
            RangeSpec::Valid(a, b) => Some((a, b)),
            RangeSpec::Invalid(_) => unreachable!(),
        };
        // Confine all brief file lookups strictly under `root` so `harness_lint_brief`
        // never stats or reads arbitrary paths outside `project_root`.
        if !crate::brief_lint::is_lexically_within(root, p) {
            continue;
        }
        let Some(path) = crate::brief_lint::resolve_confined_path(root, p) else {
            if (p.contains('/') || p.contains('\\')) && !missing.iter().any(|m| m == p) {
                missing.push(p.to_string());
            }
            continue;
        };
        if path.is_dir() {
            if !folders.iter().any(|f| f == p) {
                folders.push(p.to_string());
            }
            continue;
        }
        if !path.is_file() {
            if (p.contains('/') || p.contains('\\')) && !missing.iter().any(|m| m == p) {
                missing.push(p.to_string());
            }
            continue;
        }
        let key = path;
        let full = named.len() >= LINT_MAX_FILES;
        match named.iter_mut().find(|n| n.path == key) {
            Some(n) => match range {
                Some(r) => n.ranges.push(r),
                None => n.whole = true,
            },
            None if !full => named.push(Named {
                shown: p.to_string(),
                path: key,
                ranges: range.into_iter().collect(),
                whole: range.is_none(),
            }),
            None => {}
        }
    }
    let mut sized: Vec<(String, u64, bool)> = named
        .iter()
        .map(|n| {
            let size = std::fs::metadata(&n.path).map(|m| m.len()).unwrap_or(0);
            let partial = !n.whole && !n.ranges.is_empty();
            let bytes = if partial && size <= LINT_READ_MAX {
                range_bytes(&n.path, &n.ranges).unwrap_or(size).min(size)
            } else {
                size
            };
            let shown = if partial {
                let r: Vec<String> = n.ranges.iter().map(|(a, b)| format!("{a}-{b}")).collect();
                format!("{} (lines {})", n.shown, r.join(", "))
            } else {
                n.shown.clone()
            };
            (shown, bytes, partial)
        })
        .collect();
    sized.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let bytes: u64 = sized.iter().map(|s| s.1).sum();
    let tokens = bytes.div_ceil(BYTES_PER_TOKEN);
    let plan = cfg.templates.plan_tokens;
    let mut summary = format!(
        "This brief asks for about {} tokens of reading before any work: {} file{}, {} bytes (estimate: bytes / {BYTES_PER_TOKEN}).",
        group(tokens),
        sized.len(),
        if sized.len() == 1 { "" } else { "s" },
        group(bytes)
    );
    let share = tokens.saturating_mul(100) / plan.max(1);
    summary.push_str(&format!(
        " That is {share}% of the {} tokens an agent should plan to end by.",
        group(plan)
    ));
    if share >= 50 {
        summary.push_str(
            " Split the work, or name line ranges instead of whole files, so the agent has room to work.",
        );
    }
    let largest: Vec<Value> = sized
        .iter()
        .take(5)
        .map(|(shown, b, _)| {
            Value::obj(vec![
                ("file", Value::str(shown.clone())),
                ("tokens", Value::int(b.div_ceil(BYTES_PER_TOKEN) as i64)),
            ])
        })
        .collect();
    let mut v = Value::obj(vec![
        ("summary", Value::str(summary)),
        ("tokens", Value::int(tokens as i64)),
        ("bytes", Value::int(bytes as i64)),
        ("files", Value::int(sized.len() as i64)),
        ("largest", Value::Array(largest)),
    ]);
    if !missing.is_empty() {
        v.set(
            "not_found",
            Value::Array(missing.into_iter().take(20).map(Value::str).collect()),
        );
    }
    if !folders.is_empty() {
        v.set(
            "folders_not_counted",
            Value::Array(folders.into_iter().take(20).map(Value::str).collect()),
        );
    }
    let mut aug = crate::brief_lint::check_brief(root, text);
    if !invalid_ranges.is_empty() {
        aug.handoff_index_errors.extend(invalid_ranges);
        aug.verdict = "block";
    }
    crate::brief_lint::apply_to_value(&mut v, &aug);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defs(cfg: &Config) -> HashMap<String, Value> {
        let mut m = HashMap::new();
        for r in &cfg.routes {
            for t in std::iter::once(&r.tool).chain(&r.also) {
                m.insert(
                    t.clone(),
                    mh_json::parse(&format!(
                        r#"{{"name":"{t}","description":"d {t}","inputSchema":{{"type":"object","properties":{{"q":{{"type":"string"}}}}}}}}"#
                    ))
                    .unwrap(),
                );
            }
        }
        m
    }

    fn all(_: &str) -> bool {
        true
    }

    /// With a short list, an unlisted tool comes with the harness_call
    /// that runs it, and one named in the question is answered first.
    #[test]
    fn an_unlisted_tool_comes_with_its_harness_call() {
        let cfg = Config::builtin();
        let tools = defs(&cfg);
        let listed = |n: &str| n == "chisel_diff_impact";
        let v = ask(&cfg, &tools, &listed, "who breaks if I change this file");
        let t = &v.get("tools").unwrap().as_array().unwrap()[0];
        assert_eq!(
            t.get("tool").and_then(Value::as_str),
            Some("wikifier_get_dependents")
        );
        assert!(t.get("inputSchema").unwrap().get("properties").is_some());
        let how = t.get("not_listed").and_then(Value::as_str).unwrap();
        assert!(
            how.contains(r#"harness_call {"tool": "wikifier_get_dependents", "arguments""#),
            "{how}"
        );
        // A listed tool needs no such line.
        let v = ask(
            &cfg,
            &tools,
            &listed,
            "which tests do I need to run for what I just changed",
        );
        let t = &v.get("tools").unwrap().as_array().unwrap()[0];
        assert_eq!(
            t.get("tool").and_then(Value::as_str),
            Some("chisel_diff_impact")
        );
        assert!(t.get("not_listed").is_none(), "{}", t.to_json());
        // Named outright: that tool first, whatever the routes say.
        let v = ask(
            &cfg,
            &tools,
            &listed,
            "schema of trammel_verify_step please",
        );
        assert_eq!(first_tool(&v), "trammel_verify_step");
        // Without a short list a named tool changes nothing.
        let v = ask(&cfg, &tools, &all, "schema of trammel_verify_step please");
        assert!(
            !v.to_json().contains("named in the question"),
            "{}",
            v.to_json()
        );
    }

    /// A lane reviewer's question is answered with the worktree form of
    /// the seeded-fault calls (Probatio 0.12's worktree_root and
    /// targetDir), not the bare tool that would read the main checkout.
    #[test]
    fn a_freshness_question_gets_harness_status_not_vigil() {
        // Field report 2026-12-11 (F4): these matched nothing, or Vigil on
        // the word "stale".
        let cfg = Config::builtin();
        let tools = defs(&cfg);
        let names = |v: &Value| -> Vec<String> {
            v.get("tools")
                .and_then(Value::as_array)
                .unwrap()
                .iter()
                .filter_map(|t| t.get("tool").and_then(Value::as_str).map(str::to_string))
                .collect()
        };
        for q in [
            "is the index up to date",
            "is the map up to date",
            "is the index stale",
            "how old is the map",
            "is the stele index current",
            // Re-run of the combined test (weak spot): stele_find_references
            // came first and harness_status third.
            "how fresh is the code index",
            "how fresh is the map",
            "is the snapshot fresh",
            "is the code index out of date",
            "is the index behind",
            "is the code index current",
            "how stale is the index",
            "how old is the snapshot",
        ] {
            let v = ask(&cfg, &tools, &all, q);
            let got = names(&v);
            assert_eq!(
                got.first().map(String::as_str),
                Some("harness_status"),
                "{q}: {got:?}"
            );
            assert!(!got.iter().any(|t| t.starts_with("vigil_")), "{q}: {got:?}");
            let how = v.get("tools").unwrap().as_array().unwrap()[0]
                .get("how")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            assert!(
                how.contains("stele_doctor")
                    && how.contains("chisel_stats")
                    && how.contains("wikifier_health")
                    && how.contains("refresh")
                    && how.contains("say so in the answer"),
                "{q}: {how}"
            );
        }
        // Processes still go to Vigil.
        for q in [
            "is a background process stuck",
            "is this wait stale",
            "is a wait stale",
            "is a background process stale",
        ] {
            let v = ask(&cfg, &tools, &all, q);
            assert_eq!(first_tool(&v), "vigil_stale", "{q}");
            assert!(!names(&v).contains(&"harness_status".to_string()), "{q}");
        }
    }

    #[test]
    fn a_lane_question_gets_the_worktree_form() {
        let cfg = Config::builtin();
        let tools = defs(&cfg);
        for q in [
            "which changed lines does no test hold in this lane",
            "review a lane: are the changed lines actually tested",
        ] {
            let v = ask(&cfg, &tools, &all, q);
            assert_eq!(first_tool(&v), "probatio_mutate_diff", "{q}");
            let t = &v.get("tools").unwrap().as_array().unwrap()[0];
            let how = t.get("how").and_then(Value::as_str).unwrap_or("");
            assert!(
                how.contains("worktree_root: <worktree>")
                    && how.contains("since: \"<base>...HEAD\"")
                    && how.contains("targetDir")
                    && how.contains("estimate: true"),
                "{q}: {how}"
            );
        }
        let v = ask(
            &cfg,
            &tools,
            &all,
            "seed these faults and say which survive",
        );
        assert_eq!(first_tool(&v), "probatio_seed_faults");
        let t = &v.get("tools").unwrap().as_array().unwrap()[0];
        assert!(t
            .get("how")
            .and_then(Value::as_str)
            .is_some_and(|h| h.contains("faults: [{file, line, replacement")));
        // A route with no `how` adds none, and `also` tools carry none.
        let v = ask(&cfg, &tools, &all, "who breaks if I change this file");
        assert!(!v.to_json().contains("\"how\""), "{}", v.to_json());
    }

    // A question in the server's first moment, before a backend's tools
    // are listed, is not "no route matched".
    #[test]
    fn a_matched_route_without_its_tool_says_so() {
        let cfg = Config::builtin();
        let v = ask(
            &cfg,
            &HashMap::new(),
            &all,
            "is a background process or wait stuck",
        );
        let note = v.get("note").and_then(Value::as_str).unwrap_or("");
        assert!(note.contains("not loaded"), "{}", v.to_json());
        assert!(!v.to_json().contains("\"vigil_stale\""), "{}", v.to_json());
        // Nothing matches at all: the menu, as before.
        let none = ask(&cfg, &defs(&cfg), &all, "zzz qqq");
        let note = none.get("note").and_then(Value::as_str).unwrap_or("");
        assert!(note.contains("no route matched"), "{}", none.to_json());
    }

    fn first_tool(v: &Value) -> String {
        v.get("tools").unwrap().as_array().unwrap()[0]
            .get("tool")
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    }

    /// The phrases agents really write (report Part 9 and 11) find the tool.
    #[test]
    fn agents_words_find_the_tool() {
        let cfg = Config::builtin();
        let tools = defs(&cfg);
        for (q, want) in [
            (
                "seed three faults and say which test fails",
                "probatio_mutate_diff",
            ),
            (
                "would a test fail if this line were wrong?",
                "probatio_mutate_diff",
            ),
            ("find tests that cannot fail", "probatio_mutate_diff"),
            ("does a test hold this fix", "probatio_seed_faults"),
            ("take nothing on its word", "adsertio_claim"),
            ("state a result so it can be checked", "adsertio_claim"),
            (
                "which tests do I need to run for what I just changed",
                "chisel_diff_impact",
            ),
            (
                "who breaks if I change this file",
                "wikifier_get_dependents",
            ),
            (
                "what is waiting, running, blocked on what",
                "libellus_board",
            ),
            (
                "check the commit before a push or merge and keep the receipt",
                "trammel_verify_step",
            ),
            ("hand back so it survives a restart", "hub_hand_back"),
            ("which agent has gone quiet", "hub_list_agents"),
            ("where is stream_seed defined", "stele_find_references"),
        ] {
            let v = ask(&cfg, &tools, &all, q);
            assert_eq!(first_tool(&v), want, "{q}: {}", v.to_json());
            let t = &v.get("tools").unwrap().as_array().unwrap()[0];
            assert!(t.get("inputSchema").unwrap().get("properties").is_some());
            assert!(v.get("tools").unwrap().as_array().unwrap().len() <= ASK_MAX);
        }
        // A tool that is off is never offered.
        let mut fewer = tools.clone();
        fewer.remove("probatio_mutate_diff");
        let v = ask(&cfg, &fewer, &all, "tests that cannot fail");
        assert!(!v.to_json().contains("\"probatio_mutate_diff\""));
        // Faults seeded by hand go to probatio_seed_faults (with mutate_patch alongside).
        for q in [
            "seed these faults",
            "sed a fault in and run the narrow test",
        ] {
            let v = ask(&cfg, &tools, &all, q);
            let first = v.get("tools").unwrap().as_array().unwrap()[0].clone();
            assert_eq!(
                first.get("tool").and_then(Value::as_str),
                Some("probatio_seed_faults"),
                "{q}"
            );
        }
        // Nothing matches: the menu, not a guess.
        let v = ask(&cfg, &tools, &all, "zzz qqq");
        assert!(v.get("tools").unwrap().as_array().unwrap().is_empty());
        assert!(!v.get("routes").unwrap().as_array().unwrap().is_empty());
    }

    #[test]
    fn templates_fill_names_and_drop_lines_of_tools_that_are_off() {
        let cfg = Config::builtin();
        let all = |_: &str| true;
        let card = template(&cfg, &all, "builder").unwrap();
        assert!(card.contains("stele_find_definition / stele_find_references"));
        assert!(
            !card.contains("tokens") && !card.contains("300,000"),
            "{card}"
        );
        assert!(mh_core::config::placeholders(&card).is_empty(), "{card}");
        let no_probatio = |t: &str| !t.starts_with("probatio_");
        let card = template(&cfg, &no_probatio, "builder").unwrap();
        assert!(!card.contains("probatio"), "{card}");
        assert!(card.contains("stele_find_definition"));
        for kind in [
            "reviewer", "finisher", "checker", "handback", "review", "lead",
        ] {
            assert!(!template(&cfg, &all, kind).unwrap().is_empty(), "{kind}");
        }
        assert!(template(&cfg, &all, "finisher")
            .unwrap()
            .contains("run and record, change nothing"));
        assert!(template(&cfg, &all, "checker")
            .unwrap()
            .contains("judge, fail closed"));
        let e = template(&cfg, &all, "poet").unwrap_err();
        assert!(e.contains("builder"), "{e}");
    }

    /// With a short list, a template ends with one line naming the tools
    /// it names that the list hides, each once, and how to reach them.
    #[test]
    fn templates_say_how_to_reach_tools_the_short_list_hides() {
        let mut cfg = Config::builtin();
        let all = |_: &str| true;
        cfg.listed_tools = Some(vec!["stele_*".into(), "probatio_*".into()]);
        let card = template(&cfg, &all, "builder").unwrap();
        let last = card.lines().last().unwrap();
        assert!(
            last.starts_with(
                "Not in your tool list, so run them through harness_call {tool, arguments}: "
            ),
            "{last}"
        );
        let named: Vec<&str> = last
            .rsplit(": ")
            .next()
            .unwrap()
            .trim_end_matches('.')
            .split(", ")
            .collect();
        assert!(
            named.iter().all(|t| !t.starts_with("stele_")
                && !t.starts_with("probatio_")
                && !t.starts_with("harness_")),
            "{last}"
        );
        let mut once = named.clone();
        once.dedup();
        assert_eq!(named, once);
        assert!(named.iter().all(|t| card.matches(t).count() >= 2), "{card}");
        cfg.listed_tools = None;
        assert!(!template(&cfg, &all, "builder")
            .unwrap()
            .contains("harness_call"));
    }

    #[test]
    fn a_brief_is_sized_by_the_files_it_names() {
        let root = std::env::temp_dir().join(format!("mh-lint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/big.rs"), "x".repeat(4000)).unwrap();
        let lines: String = (0..100).map(|_| "123456789\n").collect();
        std::fs::write(root.join("src/lines.rs"), &lines).unwrap();
        std::fs::write(root.join("notes.md"), "y".repeat(400)).unwrap();
        let brief = "Read `src/big.rs` and src/lines.rs:11-20, then notes.md. \
                     Also src/big.rs again, src/gone.rs, and the folder src/. See https://x.y/z.rs";
        let cfg = Config::builtin();
        let v = lint_brief(&cfg, &root, brief);
        // 4000 + 10 lines of 10 bytes + 400 bytes; tokens = bytes / 4.
        assert_eq!(v.get("bytes").unwrap().as_i64(), Some(4500));
        assert_eq!(v.get("tokens").unwrap().as_i64(), Some(1125));
        assert_eq!(v.get("files").unwrap().as_i64(), Some(3));
        let largest = v.get("largest").unwrap().as_array().unwrap();
        assert_eq!(largest[0].get("file").unwrap().as_str(), Some("src/big.rs"));
        assert!(v
            .get("summary")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("about 1,125 tokens"));
        assert!(v.to_json().contains("src/gone.rs"));
        assert!(v.to_json().contains("folders_not_counted"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn negative_triggers_demote_wrong_route_and_redirect_to_route_to() {
        let cfg = Config::builtin();
        let tools = defs(&cfg);

        // Private note to self triggers relatum_new's do_not_use_for -> libellus_note.
        let v = ask(&cfg, &tools, &all, "private note to self or dead end");
        assert_eq!(first_tool(&v), "libellus_note", "{}", v.to_json());
        let rerouted = v
            .get("rerouted")
            .and_then(Value::as_array)
            .expect("rerouted present");
        assert!(
            rerouted.iter().any(|r| {
                r.get("from").and_then(Value::as_str) == Some("relatum_new")
                    && r.get("to").and_then(Value::as_str) == Some("libellus_note")
            }),
            "{}",
            v.to_json()
        );

        // Git commit history / rationale triggers stele_find_references's do_not_use_for -> wikifier_why_file.
        let v2 = ask(
            &cfg,
            &tools,
            &all,
            "git commit history or file change rationale",
        );
        assert_eq!(first_tool(&v2), "wikifier_why_file", "{}", v2.to_json());

        // Template composition attaches DomainPacks & identical verification_contract.
        let vc = mh_core::contract::VerificationContract::from_value(
            &mh_json::parse(r#"{"risk_tier":"R1","required_oracles":["cargo test"]}"#).unwrap(),
        )
        .unwrap();
        let b =
            template_composed(&cfg, &all, "builder", &["r-7#rust-std".into()], Some(&vc)).unwrap();
        let c =
            template_composed(&cfg, &all, "critic", &["r-7#rust-std".into()], Some(&vc)).unwrap();
        assert!(b.contains("r-7#rust-std") && c.contains("r-7#rust-std"));
        assert!(
            b.contains("## Verification Contract (Chisel)")
                && c.contains("## Verification Contract (Chisel)")
        );
        assert!(b.contains("risk_tier: R1") && c.contains("risk_tier: R1"));
    }

    #[test]
    fn mnema_atlas_and_praxis_routes_and_negative_triggers() {
        let cfg = Config::builtin();
        let tools = defs(&cfg);

        for (q, want) in [
            (
                "recall cross-project semantic memory across repos",
                "mnema_recall",
            ),
            (
                "macro architecture Leiden communities and Brandes God Nodes",
                "atlas_query_subgraph",
            ),
            (
                "which lessons or oracles apply to this task",
                "praxis_select",
            ),
            ("do I need new tests or minimal test plan", "praxis_select"),
        ] {
            let v = ask(&cfg, &tools, &all, q);
            assert_eq!(first_tool(&v), want, "{q}: {}", v.to_json());
        }

        // Negative triggers redirect away from atlas/mnema/praxis to the single owner.
        for (q, want, from) in [
            (
                "single-repo symbol callers or definition",
                "stele_find_references",
                "atlas_query_subgraph",
            ),
            (
                "single-repo file importers or dependents",
                "wikifier_get_dependents",
                "atlas_query_subgraph",
            ),
            (
                "cross-project semantic recall",
                "mnema_recall",
                "praxis_select",
            ),
            ("project rule or convention", "relatum_new", "mnema_recall"),
        ] {
            let v = ask(&cfg, &tools, &all, q);
            assert_eq!(first_tool(&v), want, "{q}: {}", v.to_json());
            let rerouted = v
                .get("rerouted")
                .and_then(Value::as_array)
                .expect("rerouted present");
            assert!(
                rerouted.iter().any(|r| {
                    r.get("from").and_then(Value::as_str) == Some(from)
                        && r.get("to").and_then(Value::as_str) == Some(want)
                }),
                "{q}: {}",
                v.to_json()
            );
        }
    }
}
