//! Inline-script forbidden-CLI detection, dynamic obfuscation guard, shell
//! variable/splat/alias tracking and expansion, and PowerShell pipeline target
//! propagation (`C1-RT-9`, `MR2-S-1`, `MR2-L-1`).

use super::shell_lex::{cmd_stem, Segment};
use super::shell_ps_vars::{
    eval_ps_join_tokens, extract_ps_hashtable_values, extract_ps_join_paths, parse_alias_cmdlet,
    parse_ps_var_cmdlet,
};
use super::spec_lock;
use mh_core::Config;
use std::collections::HashMap;
use std::path::Path;

pub(super) use super::shell_obf::{
    pipe_producer_stage, script_forbidden_cli_reason, script_obfuscation_reason,
    shell_obfuscation_reason, PipeStage,
};

pub(super) fn collapse_string_concat(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut in_quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = in_quote {
            if c == '\\' && i + 1 < chars.len() {
                out.push(c);
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == q {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if chars.get(j) == Some(&'+') {
                    let mut k = j + 1;
                    while k < chars.len() && chars[k].is_whitespace() {
                        k += 1;
                    }
                    if let Some(&q2 @ ('\'' | '"')) = chars.get(k) {
                        in_quote = Some(q2);
                        i = k + 1;
                        continue;
                    }
                } else if j > i + 1 && chars.get(j) == Some(&q) {
                    // Python/C-style adjacent string literal concatenation (`'.sig' 'illum'`).
                    i = j + 1;
                    continue;
                }
                in_quote = None;
                out.push(c);
                i += 1;
                continue;
            }
            out.push(c);
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' {
            in_quote = Some(c);
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Shell variable, multi-value/splat, and command-alias table tracked across
/// segments (`$a='.sigillum'`, `$p=@{Path=...}`, `foreach ($f in ...)`, `sv`/`nv`,
/// `sal`/`Set-Alias`, `set X=.sigillum`, `A=.sigillum`, `export A=.sigillum`).
#[derive(Default)]
pub(super) struct VarTable {
    pub(super) vars: HashMap<String, String>,
    pub(super) multi_vars: HashMap<String, Vec<String>>,
    pub(super) aliases: HashMap<String, String>,
    saw_protected_assign: bool,
}

impl VarTable {
    fn eval_ps_rhs(&self, rhs: &[String]) -> String {
        if let Some(joined) = eval_ps_join_tokens(rhs) {
            return joined;
        }
        if let Some(rendered) = super::shell_deobf::eval_ps_format_tokens(rhs)
            .into_iter()
            .next()
        {
            return rendered;
        }
        if let Some(jp) = extract_ps_join_paths(rhs).into_iter().next() {
            return jp;
        }
        if let Some(ctor_path) = super::shell_obf::extract_ps_ctor_path(rhs) {
            return ctor_path;
        }
        rhs.iter()
            .filter(|t| t.trim() != "@")
            .map(|t| t.trim().trim_matches(|c| c == '\'' || c == '"'))
            .collect::<Vec<_>>()
            .join("")
    }

    fn insert_multi(&mut self, key: &str, vals: Vec<String>, cfg: &Config, project: &Path) {
        let mut expanded_vals: Vec<String> = Vec::with_capacity(vals.len());
        let mut preferred: Option<String> = None;
        for raw in vals {
            let exp = self.expand(&raw);
            let res = collapse_concat_expr(&exp).unwrap_or(exp);
            if looks_like_protected_token(&res, cfg, project) {
                self.saw_protected_assign = true;
                if preferred.is_none() {
                    preferred = Some(res.clone());
                }
            }
            if !res.is_empty() {
                expanded_vals.push(res);
            }
        }
        let primary = preferred
            .or_else(|| expanded_vals.first().cloned())
            .unwrap_or_default();
        let low = key.to_ascii_lowercase();
        if !primary.is_empty() {
            self.vars.insert(low.clone(), primary);
        }
        if !expanded_vals.is_empty() {
            self.multi_vars.insert(low, expanded_vals);
        }
    }

    /// Inspect `seg` for variable assignments, loops (`foreach`), `sv`/`nv`,
    /// `sal`/`Set-Alias`, and `set`/`export`, recording them in the table.
    pub(super) fn record_assignments(
        &mut self,
        seg: &Segment,
        cfg: &Config,
        project: &Path,
    ) -> bool {
        if seg.tokens.is_empty() {
            return false;
        }
        let first = seg.tokens[0].text.trim();
        // PowerShell: `$a = ...` or `$a=...`
        if let Some(rest) = first.strip_prefix('$') {
            if let Some((k, v)) = rest.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches(|c| c == '\'' || c == '"');
                if is_var_ident(key) && !val.is_empty() {
                    self.insert(key, val, cfg, project);
                    return seg.tokens.len() == 1;
                }
            } else if is_var_ident(rest)
                && seg
                    .tokens
                    .get(1)
                    .is_some_and(|t| matches!(t.text.trim(), "=" | "+="))
                && seg.tokens.len() >= 3
            {
                let rhs: Vec<String> = seg.tokens[2..]
                    .iter()
                    .map(|t| self.expand(t.text.trim()))
                    .collect();
                if rhs
                    .iter()
                    .any(|t| looks_like_protected_token(t, cfg, project))
                {
                    self.saw_protected_assign = true;
                }
                if let Some(hvals) = extract_ps_hashtable_values(&rhs) {
                    self.insert_multi(rest, hvals, cfg, project);
                    return true;
                }
                if rhs.first().map(|s| s.trim()) == Some("@") && rhs.len() >= 2 {
                    let items: Vec<String> = rhs[1..]
                        .iter()
                        .map(|s| s.trim().trim_matches(|c| c == '\'' || c == '"').to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !items.is_empty() {
                        self.insert_multi(rest, items, cfg, project);
                        return true;
                    }
                }
                let val = self.eval_ps_rhs(&rhs);
                let combined = if seg.tokens[1].text.trim() == "+=" {
                    format!(
                        "{}{val}",
                        self.vars
                            .get(&rest.to_ascii_lowercase())
                            .cloned()
                            .unwrap_or_default()
                    )
                } else {
                    val
                };
                self.insert(rest, &combined, cfg, project);
                return true;
            }
        }
        let stem0 = cmd_stem(first);
        // PowerShell `foreach ($f in ...)` and POSIX `for f in ...` (`MR2-L-1`).
        if matches!(stem0.as_str(), "foreach" | "for")
            && seg.tokens.len() >= 4
            && seg.tokens[2].text.trim().eq_ignore_ascii_case("in")
        {
            let var_name = seg.tokens[1].text.trim().trim_start_matches('$');
            if is_var_ident(var_name) {
                let items: Vec<String> = seg.tokens[3..]
                    .iter()
                    .map(|t| t.text.trim())
                    .filter(|t| !t.is_empty() && *t != "@")
                    .map(|t| t.trim_matches(|c| c == '\'' || c == '"').to_string())
                    .collect();
                if !items.is_empty() {
                    self.insert_multi(var_name, items, cfg, project);
                    return true;
                }
            }
        }
        // PowerShell `Set-Variable`/`sv`/`New-Variable`/`nv` (`MR2-L-1`).
        if matches!(
            stem0.as_str(),
            "set-variable" | "sv" | "new-variable" | "nv"
        ) {
            if let Some((key, raw_vals)) = parse_ps_var_cmdlet(&seg.tokens[1..]) {
                if is_var_ident(&key) {
                    let rhs: Vec<String> = raw_vals.iter().map(|t| self.expand(t)).collect();
                    if let Some(hvals) = extract_ps_hashtable_values(&rhs) {
                        self.insert_multi(&key, hvals, cfg, project);
                    } else {
                        let val = self.eval_ps_rhs(&rhs);
                        self.insert(&key, &val, cfg, project);
                    }
                    return true;
                }
            }
        }
        // PowerShell `Set-Alias`/`sal`/`New-Alias`/`nal` and POSIX `alias` (`MR2-L-1`).
        if matches!(
            stem0.as_str(),
            "set-alias" | "sal" | "new-alias" | "nal" | "alias"
        ) {
            if let Some((alias_k, target)) = parse_alias_cmdlet(&stem0, &seg.tokens[1..]) {
                let exp_target = self.expand(&target);
                self.aliases.insert(alias_k, exp_target);
                return true;
            }
        }
        // cmd.exe: `set X=.sigillum` or `set "X=.sigillum"`
        if stem0 == "set" || stem0 == "export" {
            let mut recorded = false;
            for tok in &seg.tokens[1..] {
                let raw = tok.text.trim();
                if raw.starts_with('/') || raw.starts_with('-') {
                    continue;
                }
                if let Some((k, v)) = raw.split_once('=') {
                    let key = k.trim();
                    let val = v.trim().trim_matches(|c| c == '\'' || c == '"');
                    if is_var_ident(key) {
                        self.insert(key, val, cfg, project);
                        recorded = true;
                    }
                }
            }
            if recorded {
                return true;
            }
        }
        // POSIX: `A=.sigillum` (either standalone or prefix env assignment)
        let mut all_assign = true;
        for tok in &seg.tokens {
            let raw = tok.text.trim();
            if let Some((k, v)) = raw.split_once('=') {
                if is_var_ident(k) {
                    let val = v.trim().trim_matches(|c| c == '\'' || c == '"');
                    self.insert(k, val, cfg, project);
                    continue;
                }
            }
            all_assign = false;
            break;
        }
        all_assign && !seg.tokens.is_empty()
    }

    fn insert(&mut self, key: &str, val: &str, cfg: &Config, project: &Path) {
        let expanded = self.expand(val);
        let resolved = collapse_concat_expr(&expanded).unwrap_or(expanded);
        if looks_like_protected_token(&resolved, cfg, project) {
            self.saw_protected_assign = true;
        }
        self.vars.insert(key.to_ascii_lowercase(), resolved);
    }

    /// Expand `$var`, `${var}`, `%VAR%`, and `!VAR!` references using recorded
    /// assignments.
    pub(super) fn expand(&self, input: &str) -> String {
        if self.vars.is_empty()
            || (!input.contains('$') && !input.contains('%') && !input.contains('!'))
        {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'$' {
                if bytes.get(i + 1) == Some(&b'{') {
                    if let Some(rel_end) = input[i + 2..].find('}') {
                        let expr = &input[i + 2..i + 2 + rel_end];
                        let resolved = if let Some((name, op)) = expr.split_once(':') {
                            self.vars
                                .get(&name.to_ascii_lowercase())
                                .and_then(|v| super::shell_deobf::eval_posix_var_op(v, op))
                        } else {
                            self.vars.get(&expr.to_ascii_lowercase()).cloned()
                        };
                        if let Some(val) = resolved {
                            out.push_str(&val);
                            i = i + 2 + rel_end + 1;
                            continue;
                        }
                    }
                } else {
                    let mut j = i + 1;
                    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_')
                    {
                        j += 1;
                    }
                    if j > i + 1 {
                        let name = &input[i + 1..j];
                        if let Some(val) = self.vars.get(&name.to_ascii_lowercase()) {
                            out.push_str(val);
                            i = j;
                            continue;
                        }
                    }
                }
            } else if bytes[i] == b'%' || bytes[i] == b'!' {
                let delim = bytes[i];
                if let Some(rel_end) = input[i + 1..].find(delim as char) {
                    let expr = &input[i + 1..i + 1 + rel_end];
                    let resolved = if let Some((name, op)) = expr.split_once(':') {
                        if is_var_ident(name) {
                            self.vars
                                .get(&name.to_ascii_lowercase())
                                .and_then(|v| super::shell_deobf::eval_cmd_var_op(v, op))
                        } else {
                            None
                        }
                    } else if is_var_ident(expr) {
                        self.vars.get(&expr.to_ascii_lowercase()).cloned()
                    } else {
                        None
                    };
                    if let Some(val) = resolved {
                        out.push_str(&val);
                        i = i + 1 + rel_end + 1;
                        continue;
                    }
                }
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    /// Fail closed when earlier segments assigned a protected path fragment AND
    /// a write segment uses unresolved variable, splat (`@var`), or concatenation syntax.
    pub(super) fn has_protected_indirection(&self, seg: &Segment) -> bool {
        if !self.saw_protected_assign {
            return false;
        }
        seg.tokens.iter().any(|t| {
            t.text.contains('$')
                || t.text.contains('%')
                || t.text.contains('!')
                || t.text.contains('+')
                || t.text.eq_ignore_ascii_case("-join")
                || t.text.eq_ignore_ascii_case("-f")
                || t.text.trim().strip_prefix('@').is_some_and(is_var_ident)
        })
    }
}

pub(super) fn strip_expr_piece(s: &str) -> String {
    s.split('+')
        .map(|p| {
            p.trim()
                .trim_matches(|c| matches!(c, '(' | ')' | '\'' | '"'))
                .trim()
        })
        .collect::<Vec<_>>()
        .join("")
}

pub(super) fn collapse_concat_expr(s: &str) -> Option<String> {
    let t = s.trim();
    if !(t.contains('+') || t.starts_with('(') || t.ends_with(')')) {
        return None;
    }
    let collapsed = strip_expr_piece(t);
    (!collapsed.is_empty() && collapsed != t).then_some(collapsed)
}

pub(super) fn is_var_ident(s: &str) -> bool {
    let mut b = s.bytes();
    b.next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn looks_like_protected_token(val: &str, cfg: &Config, project: &Path) -> bool {
    let low = val.trim().replace('\\', "/").to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    if low.contains(".sigillum")
        || low.contains("spec-lock.manifest")
        || low.contains("allowlist.json")
        || low.contains("allowed_signers")
        || low.contains("_harness/gate")
    {
        return true;
    }
    for (pat, _) in spec_lock::effective_patterns(cfg, project) {
        let p_low = pat.replace('\\', "/").to_ascii_lowercase();
        let fname = p_low.rsplit('/').next().unwrap_or(&p_low);
        if (!fname.is_empty() && !fname.contains('*') && low.contains(fname))
            || (!p_low.contains('*') && (low == p_low || p_low.starts_with(&format!("{low}/"))))
        {
            return true;
        }
    }
    false
}
