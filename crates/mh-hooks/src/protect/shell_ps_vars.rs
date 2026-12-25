//! PowerShell variable, hashtable splatting, `-join`, inline `Join-Path`,
//! `Set-Variable`/`sv`/`New-Variable`/`nv`, and `Set-Alias`/`sal` parsers
//! extracted from [`super::shell_vars`] for modularity (`MR2-S-1`, `MR2-L-1`).

use super::shell_lex::{expand_home_prefix, Tok};

fn strip_ps_atom(s: &str) -> String {
    s.split('+')
        .map(|p| {
            p.trim()
                .trim_matches(|c| matches!(c, '(' | ')' | '\'' | '"'))
                .trim()
        })
        .collect::<Vec<_>>()
        .join("")
}

/// Evaluate PowerShell `-join` expressions in both binary form
/// (`'.s','ig' -join ''`, `'.sigillum','spec-lock.manifest' -join '/'`)
/// and unary form (`-join ('.s','ig')`, `MR2-S-1`).
pub(super) fn eval_ps_join_tokens(tokens: &[String]) -> Option<String> {
    let jpos = tokens
        .iter()
        .position(|t| t.eq_ignore_ascii_case("-join"))?;
    let collect_items = |slice: &[String]| -> Vec<String> {
        let mut items = Vec::new();
        for tok in slice {
            let trimmed = tok.trim();
            if trimmed == "@" || trimmed == "@{" || trimmed == "}" {
                continue;
            }
            if trimmed.starts_with('-') && trimmed.len() > 1 {
                continue;
            }
            for part in trimmed.split(',') {
                let piece = strip_ps_atom(part);
                if !piece.is_empty() {
                    items.push(piece);
                }
            }
        }
        items
    };
    if jpos > 0 {
        let items = collect_items(&tokens[..jpos]);
        if !items.is_empty() {
            let sep = tokens
                .get(jpos + 1)
                .map(|s| strip_ps_atom(s))
                .unwrap_or_default();
            return Some(items.join(&sep));
        }
    }
    let after = collect_items(&tokens[jpos + 1..]);
    (!after.is_empty()).then(|| after.join(""))
}

/// Evaluate inline `Join-Path` (and `[IO.Path]::Combine`) invocations anywhere
/// inside write/ctor/assignment tokens, emitting 2-segment, 3-segment, and
/// full `/`-joined candidates (`MR2-L-1`).
pub(super) fn extract_ps_join_paths(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..tokens.len() {
        let low = tokens[i].trim().to_ascii_lowercase();
        let is_join = low == "join-path" || low.ends_with("::combine");
        if !is_join {
            continue;
        }
        let mut parts: Vec<String> = Vec::new();
        let mut j = i + 1;
        while j < tokens.len() && parts.len() < 4 {
            let t = tokens[j].trim();
            let tl = t.to_ascii_lowercase();
            if tl == "join-path" || tl.ends_with("::combine") || t == "}" || t == "@{" {
                j += 1;
                continue;
            }
            if matches!(tl.as_str(), "-path" | "-childpath" | "-additionalchildpath") {
                j += 1;
                continue;
            }
            if t.starts_with('-') {
                if let Some((_, val)) = t.split_once(':') {
                    let v = strip_ps_atom(val);
                    if !v.is_empty() {
                        parts.push(v);
                    }
                    j += 1;
                    continue;
                }
                break;
            }
            let atom = strip_ps_atom(t);
            if !atom.is_empty() {
                parts.push(atom);
            }
            j += 1;
        }
        if parts.len() >= 2 {
            let p2 = format!("{}/{}", parts[0], parts[1]);
            out.push(expand_home_prefix(&p2));
            if parts.len() >= 3 {
                let p3 = format!("{}/{}/{}", parts[0], parts[1], parts[2]);
                out.push(expand_home_prefix(&p3));
            }
            if parts.len() >= 4 {
                out.push(expand_home_prefix(&parts.join("/")));
            }
        }
    }
    out
}

/// Extract all value expressions from a PowerShell hashtable literal
/// (`@{Path='.sigillum/spec-lock.manifest'; Value='x'}`) for `@var` splatting (`MR2-L-1`).
pub(super) fn extract_ps_hashtable_values(rhs: &[String]) -> Option<Vec<String>> {
    if rhs.first().map(|s| s.trim()) != Some("@{") {
        return None;
    }
    let inner = &rhs[1..];
    let mut vals: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < inner.len() {
        let t = inner[i].trim();
        if t.is_empty() || t == "}" || t == "@{" {
            i += 1;
            continue;
        }
        if let Some((_, v)) = t.split_once('=') {
            let clean = v.trim().trim_matches(|c| c == '\'' || c == '"');
            if !clean.is_empty() {
                vals.push(clean.to_string());
            }
            i += 1;
            continue;
        }
        if inner.get(i + 1).is_some_and(|n| n.trim() == "=") {
            if let Some(v) = inner.get(i + 2) {
                let clean = v.trim().trim_matches(|c| c == '\'' || c == '"');
                if !clean.is_empty() && clean != "}" {
                    vals.push(clean.to_string());
                }
            }
            i += 3;
            continue;
        }
        i += 1;
    }
    for rendered in super::shell_deobf::eval_ps_format_tokens(inner) {
        vals.push(rendered);
    }
    if let Some(joined) = eval_ps_join_tokens(inner) {
        vals.push(joined);
    }
    vals.extend(extract_ps_join_paths(inner));
    Some(vals)
}

/// Parse PowerShell `Set-Variable` / `sv` / `New-Variable` / `nv` into
/// `(var_name, value_tokens)` (`MR2-L-1`).
pub(super) fn parse_ps_var_cmdlet(args: &[Tok]) -> Option<(String, Vec<String>)> {
    let mut name: Option<String> = None;
    let mut vals: Vec<String> = Vec::new();
    let mut in_val = false;
    let mut pos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let raw = args[i].text.trim();
        let low = raw.to_ascii_lowercase();
        if matches!(low.as_str(), "-name" | "-n") {
            in_val = false;
            if let Some(next) = args.get(i + 1) {
                name = Some(next.text.trim().trim_start_matches('$').to_string());
            }
            i += 2;
            continue;
        }
        if matches!(low.as_str(), "-value" | "-v") {
            in_val = true;
            i += 1;
            continue;
        }
        if let Some((_, v)) = raw.split_once(':') {
            if low.starts_with("-name:") || low.starts_with("-n:") {
                name = Some(v.trim().trim_start_matches('$').to_string());
                in_val = false;
                i += 1;
                continue;
            }
            if low.starts_with("-value:") || low.starts_with("-v:") {
                vals.push(v.trim().to_string());
                in_val = true;
                i += 1;
                continue;
            }
        }
        if matches!(
            low.as_str(),
            "-scope" | "-option" | "-visibility" | "-description"
        ) {
            in_val = false;
            i += 2;
            continue;
        }
        if raw.starts_with('-') && !in_val {
            i += 1;
            continue;
        }
        if in_val {
            vals.push(raw.to_string());
        } else {
            pos.push(raw.to_string());
        }
        i += 1;
    }
    let key = match name {
        Some(k) => k,
        None => {
            if pos.len() < 2 {
                return None;
            }
            let k = pos.remove(0).trim_start_matches('$').to_string();
            vals.extend(pos);
            k
        }
    };
    if key.is_empty() || vals.is_empty() {
        return None;
    }
    Some((key, vals))
}

/// Parse PowerShell `Set-Alias` / `sal` / `New-Alias` / `nal` and POSIX `alias`
/// into `(alias_name_lower, target_command)` (`MR2-L-1`).
pub(super) fn parse_alias_cmdlet(stem: &str, args: &[Tok]) -> Option<(String, String)> {
    if stem == "alias" {
        for tok in args {
            let raw = tok.text.trim();
            if raw.starts_with('-') {
                continue;
            }
            if let Some((k, v)) = raw.split_once('=') {
                let k = k.trim();
                let v = v.trim().trim_matches(|c| c == '\'' || c == '"');
                if !k.is_empty() && !v.is_empty() {
                    return Some((k.to_ascii_lowercase(), v.to_string()));
                }
            }
        }
        return None;
    }
    let mut name: Option<String> = None;
    let mut value: Option<String> = None;
    let mut pos: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let raw = args[i].text.trim();
        let low = raw.to_ascii_lowercase();
        if matches!(low.as_str(), "-name" | "-n") {
            if let Some(next) = args.get(i + 1) {
                name = Some(next.text.trim().to_string());
            }
            i += 2;
            continue;
        }
        if matches!(low.as_str(), "-value" | "-v") {
            if let Some(next) = args.get(i + 1) {
                value = Some(next.text.trim().to_string());
            }
            i += 2;
            continue;
        }
        if let Some((_, v)) = raw.split_once(':') {
            if low.starts_with("-name:") {
                name = Some(v.trim().to_string());
                i += 1;
                continue;
            }
            if low.starts_with("-value:") {
                value = Some(v.trim().to_string());
                i += 1;
                continue;
            }
        }
        if matches!(low.as_str(), "-scope" | "-option" | "-description") {
            i += 2;
            continue;
        }
        if raw.starts_with('-') {
            i += 1;
            continue;
        }
        pos.push(raw.to_string());
        i += 1;
    }
    let k = name.or_else(|| (!pos.is_empty()).then(|| pos.remove(0)))?;
    let v = value.or_else(|| (!pos.is_empty()).then(|| pos.remove(0)))?;
    (!k.is_empty() && !v.is_empty()).then(|| (k.to_ascii_lowercase(), v))
}
