//! Per-tool brief output parsers and untrusted text/error neutralizers
//! extracted from [`crate::brief`] (`MH2-11`).

use crate::run::CmdOut;
use mh_adapters::relatum;
use mh_json::Value;

const MAX_RULES: usize = 15;
const MAX_LOGS: usize = 3;
pub(super) const MAX_ERROR: usize = 300;

/// `s` on one line: untrusted sentinels/stored-data tokens neutralized, whole
/// within `n` characters, else cut at a sentence or clause end naming `rest`.
pub(super) fn one_line(s: &str, n: usize, rest: &str) -> String {
    let safe = mh_core::text::neutralize_untrusted_inline(s);
    mh_core::text::shown(&safe, n, rest)
}

/// The first line of a failed command's output, neutralized against markdown
/// heading forgery, `stored-data` breakouts, and prompt sentinels (`MH2-11`).
pub(super) fn first_err_line(out: &CmdOut, tool: &str) -> String {
    let line = out
        .stderr
        .lines()
        .chain(out.stdout.lines())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("failed with no message");
    let line = line.strip_prefix("error: ").unwrap_or(line);
    let clean = neutralise(line);
    one_line(&clean, MAX_ERROR, tool)
}

fn text_lines(s: &str) -> Vec<String> {
    s.trim_end().lines().map(str::to_string).collect()
}

/// Lines from `libellus brief` output. A missing store is silent.
pub fn libellus_lines(label: &str, tool: &str, res: Result<CmdOut, String>) -> Option<Vec<String>> {
    match res {
        Err(e) => Some(vec![format!(
            "- {label}: {}",
            one_line(&e, MAX_ERROR, tool)
        )]),
        Ok(o) if o.code != Some(0) => {
            if o.stderr.contains("no .libellus folder") {
                return None;
            }
            Some(vec![format!("- {label}: {}", first_err_line(&o, tool))])
        }
        Ok(o) if o.stdout.trim().is_empty() => None,
        Ok(o) => Some(text_lines(&o.stdout)),
    }
}

/// Lines from the Relatum rules read natively. `None` is no store.
pub fn rules_lines(
    res: Option<Result<mh_adapters::relatum::Rules, String>>,
) -> Option<Vec<String>> {
    let found = match res? {
        Err(e) => {
            return Some(vec![format!(
                "- relatum: {}",
                one_line(&e, MAX_ERROR, "relatum_check")
            )])
        }
        Ok(r) => r,
    };
    if found.rules.is_empty()
        && found.damaged.is_empty()
        && found.logs.is_empty()
        && found.bad_names.is_empty()
    {
        return None;
    }
    let mut lines = vec!["## Rules (Relatum)".to_string()];
    for n in found.rules.iter().take(MAX_RULES) {
        lines.push(format!(
            "- {} ({}): {}",
            n.id,
            n.kind,
            one_line(&n.summary, 200, "relatum_get")
        ));
    }
    if found.rules.len() > MAX_RULES {
        lines.push(format!(
            "- (+{} more: relatum_ls)",
            found.rules.len() - MAX_RULES
        ));
    }
    if !found.logs.is_empty() {
        let shown: Vec<String> = found
            .logs
            .iter()
            .take(MAX_LOGS)
            .map(
                |n| match relatum::last_section(&n.body).map(|h| mh_core::text::fit(&h, 80)) {
                    Some(mh_core::text::Fit::Whole(h) | mh_core::text::Fit::Cut(h)) => {
                        format!("{} (last: {h})", n.id)
                    }
                    _ => n.id.clone(),
                },
            )
            .collect();
        let more = found.logs.len().saturating_sub(MAX_LOGS);
        let tail = if more > 0 {
            format!(", +{more} more")
        } else {
            String::new()
        };
        lines.push(format!(
            "- Logs (not rules; relatum_get last=2 reads the newest sections): {}{tail}",
            shown.join(", ")
        ));
    }
    lines.extend(damage_lines(&found));
    Some(lines)
}

fn damage_lines(found: &relatum::Rules) -> Vec<String> {
    let mut out = Vec::new();
    if !found.damaged.is_empty() {
        let causes: Vec<String> = relatum::causes(&found.damaged)
            .iter()
            .take(4)
            .map(|(c, n)| format!("{n} {c}"))
            .collect();
        let ids: Vec<&str> = found.damaged.iter().map(|(id, _)| id.as_str()).collect();
        let place = match relatum::top_folders(&ids, 2).as_slice() {
            [] => format!(
                " ({})",
                ids.iter().take(3).copied().collect::<Vec<_>>().join(", ")
            ),
            f => format!(
                ", most in {}",
                f.iter()
                    .map(|(d, n)| format!("{d} ({n})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        out.push(format!(
            "- {} note files do not load, so they are not rules: {}{place}. relatum_check says which.",
            found.damaged.len(),
            causes.join(", ")
        ));
        let no_header = found
            .damaged
            .iter()
            .filter(|(_, w)| w == relatum::NO_HEADER)
            .count();
        if no_header * 2 >= found.damaged.len() {
            out.push(format!(
                "- {no_header} files have no header: if they are not notes, list their folders in .swarmnotes/{} (`folder/` a line) or put an empty {} file in each folder.",
                relatum::IGNORE_FILE,
                relatum::MARKER
            ));
        } else {
            out.push("- Fix each note's header (kind, summary), or move files that are not notes to `.swarmwork/`.".to_string());
        }
    }
    if found.bad_names.len() >= 10 {
        out.push(format!(
            "- {} .md files have names that are not note ids (lower case, digits, '-'), so Relatum skips them; working files belong in `.swarmwork/`.",
            found.bad_names.len()
        ));
    }
    out
}

/// Lines from `adsertio view --compact ...` JSON (`{"claims":[...]}`).
pub fn claims_lines(label: &str, res: Result<CmdOut, String>) -> Option<Vec<String>> {
    let err = |m: String| Some(vec![format!("- {label}: {m}")]);
    let o = match res {
        Err(e) => return err(one_line(&e, MAX_ERROR, "adsertio_doctor")),
        Ok(o) => o,
    };
    if o.code != Some(0) {
        return err(first_err_line(&o, "adsertio_doctor"));
    }
    if o.stdout.trim().is_empty() {
        return None;
    }
    let v = match mh_json::parse(o.stdout.trim()) {
        Ok(v) => v,
        Err(e) => return err(format!("output is not JSON ({})", e.msg)),
    };
    let claims = match v
        .get("claims")
        .and_then(Value::as_array)
        .or_else(|| v.as_array())
    {
        Some(c) => c,
        None => return err("output has no claims list".to_string()),
    };
    if claims.is_empty() {
        return None;
    }
    let mut lines = vec!["## Claims unverified or refuted".to_string()];
    for c in claims {
        let f = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("?");
        lines.push(format!(
            "- [{}] {}: {}",
            f("verdict"),
            f("id"),
            one_line(f("summary"), 200, "adsertio_view")
        ));
    }
    Some(lines)
}

/// One line of a command's stdout made safe to show inside the brief.
pub fn neutralise(line: &str) -> String {
    let clean: String = line
        .chars()
        .filter_map(|c| match c {
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let body = clean.trim_start();
    let trimmed = body.trim_end();
    if !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| matches!(c, '=' | '-' | '*' | '_' | ' '))
    {
        let indent = &clean[..clean.len() - body.len()];
        return format!("{indent}[{trimmed}]");
    }
    let hashes = body.chars().take_while(|c| *c == '#').count();
    if hashes == 0 {
        return clean;
    }
    let indent = &clean[..clean.len() - body.len()];
    format!("{indent}[{}]{}", &body[..hashes], &body[hashes..])
}

/// Lines from a command whose stdout is shown under `heading`, each passed
/// through [`neutralise`].
pub fn text_section_lines(
    label: &str,
    tool: &str,
    heading: &str,
    res: Result<CmdOut, String>,
) -> Option<Vec<String>> {
    match res {
        Err(e) => Some(vec![format!(
            "- {label}: {}",
            one_line(&e, MAX_ERROR, tool)
        )]),
        Ok(o) if o.code != Some(0) => {
            Some(vec![format!("- {label}: {}", first_err_line(&o, tool))])
        }
        Ok(o) if o.stdout.trim().is_empty() => None,
        Ok(o) => {
            let mut lines = vec![heading.to_string()];
            lines.extend(text_lines(&o.stdout).iter().map(|l| neutralise(l)));
            Some(lines)
        }
    }
}
