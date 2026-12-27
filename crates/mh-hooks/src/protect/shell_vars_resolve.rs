//! Dynamic command resolution (`&`, `Get-Command`, `Set-Alias`/`sal`, `!x!`),
//! PowerShell splat/multi-var candidate expansion, and `+`/`-f`/`-join`/`Join-Path`
//! candidate collapsing extracted from [`super::shell_vars`] (`C2-RT-6`, `MR2-L-1`).

use super::shell_expand::command_index;
use super::shell_lex::{cmd_stem, expand_home_prefix, Segment, Tok};
use super::shell_ps_vars::{eval_ps_join_tokens, extract_ps_join_paths};
use super::shell_vars::{collapse_concat_expr, is_var_ident, strip_expr_piece, VarTable};

impl VarTable {
    fn resolve_alias(&self, cmd: &str) -> Option<String> {
        let mut cur = cmd.trim().to_ascii_lowercase();
        let mut resolved = None;
        for _ in 0..4 {
            let Some(next) = self.aliases.get(&cur) else {
                break;
            };
            resolved = Some(next.clone());
            cur = next.trim().to_ascii_lowercase();
        }
        resolved
    }

    /// Resolve dynamic command invocations (`& ('Rem'+'ove-Item')`,
    /// `& (Get-Command Remove-Item)`, `& $x run`, `& ("{0}{1}" -f ...)`,
    /// `cmd` delayed `!x!`, and `Set-Alias`/`sal` aliases) into an effective
    /// segment (`C2-RT-6`, `C2-RT-8`, `MR2-L-1`).
    pub(super) fn resolve_segment(&self, seg: &Segment) -> Segment {
        let Some(ci) = command_index(seg) else {
            return seg.clone();
        };
        let raw_cmd = seg.tokens[ci].text.trim();
        let has_alias = self.aliases.contains_key(&raw_cmd.to_ascii_lowercase());
        let needs_cmd_resolve = seg.ps_call_op
            || has_alias
            || raw_cmd.contains('$')
            || raw_cmd.contains('%')
            || raw_cmd.contains('!')
            || raw_cmd.contains('+')
            || seg
                .tokens
                .get(ci + 1)
                .is_some_and(|n| n.text.trim() == "+" || n.text.trim().eq_ignore_ascii_case("-f"));
        if !needs_cmd_resolve {
            return seg.clone();
        }
        let mut out = seg.clone();
        let tail: Vec<String> = seg.tokens[ci..]
            .iter()
            .map(|t| self.expand(&t.text))
            .collect();
        // PowerShell `& (Get-Command Remove-Item) ...` / `& (gcm ...) ...` (`MR2-L-1`).
        if seg.ps_call_op
            && matches!(
                cmd_stem(&tail[0]).as_str(),
                "get-command" | "gcm" | "get-alias" | "gal"
            )
            && tail.len() >= 2
        {
            let mut k = 1usize;
            while k < tail.len() {
                let low = tail[k].trim().to_ascii_lowercase();
                if matches!(low.as_str(), "-name" | "-n") {
                    k += 1;
                    break;
                }
                if matches!(low.as_str(), "-commandtype" | "-module" | "-verb" | "-noun") {
                    k += 2;
                    continue;
                }
                if low.starts_with('-') {
                    k += 1;
                    continue;
                }
                break;
            }
            if k < tail.len() {
                let mut inner_cmd =
                    collapse_concat_expr(&tail[k]).unwrap_or_else(|| tail[k].clone());
                if let Some(aliased) = self.resolve_alias(&inner_cmd) {
                    inner_cmd = aliased;
                }
                let mut rebuilt = seg.tokens[..ci].to_vec();
                rebuilt.push(Tok {
                    text: inner_cmd,
                    after_redir: seg.tokens[ci].after_redir,
                    after_stdin_redir: seg.tokens[ci].after_stdin_redir,
                    unquoted_backslash: seg.tokens[ci].unquoted_backslash,
                });
                rebuilt.extend_from_slice(&seg.tokens[ci + k + 1..]);
                out.tokens = rebuilt;
                return out;
            }
        }
        if tail
            .get(1)
            .is_some_and(|n| n.trim().eq_ignore_ascii_case("-f"))
        {
            if let Some(rendered) = super::shell_deobf::eval_ps_format_tokens(&tail)
                .into_iter()
                .next()
            {
                let mut rebuilt = seg.tokens[..ci].to_vec();
                rebuilt.push(Tok {
                    text: self.resolve_alias(&rendered).unwrap_or(rendered),
                    after_redir: seg.tokens[ci].after_redir,
                    after_stdin_redir: seg.tokens[ci].after_stdin_redir,
                    unquoted_backslash: seg.tokens[ci].unquoted_backslash,
                });
                rebuilt.extend_from_slice(&seg.tokens[ci + 2..]);
                out.tokens = rebuilt;
                return out;
            }
        }
        let mut end = 1usize;
        let mut acc = strip_expr_piece(&tail[0]);
        let mut merged_plus = tail[0].contains('+');
        while end < tail.len() {
            let cur = tail[end].trim();
            if cur == "+" {
                merged_plus = true;
                end += 1;
                if end < tail.len() {
                    acc.push_str(&strip_expr_piece(&tail[end]));
                    end += 1;
                }
                continue;
            }
            if tail[end - 1].trim().ends_with('+') || cur.starts_with('+') {
                merged_plus = true;
                acc.push_str(&strip_expr_piece(cur));
                end += 1;
                continue;
            }
            break;
        }
        let mut resolved_cmd = if merged_plus && !acc.is_empty() {
            acc
        } else {
            collapse_concat_expr(&tail[0]).unwrap_or_else(|| tail[0].clone())
        };
        if let Some(aliased) = self.resolve_alias(&resolved_cmd) {
            resolved_cmd = aliased;
        }
        if !resolved_cmd.is_empty() {
            let mut rebuilt = seg.tokens[..ci].to_vec();
            rebuilt.push(Tok {
                text: resolved_cmd,
                after_redir: seg.tokens[ci].after_redir,
                after_stdin_redir: seg.tokens[ci].after_stdin_redir,
                unquoted_backslash: seg.tokens[ci].unquoted_backslash,
            });
            rebuilt.extend_from_slice(&seg.tokens[ci + end..]);
            out.tokens = rebuilt;
        }
        out
    }

    /// Expand PowerShell splat tokens (`@p`) and multi-value loop variables
    /// (`foreach ($f in @(...))`) into concrete candidate paths (`MR2-L-1`).
    pub(super) fn splat_and_multi_candidates(&self, seg: &Segment, ci: usize) -> Vec<String> {
        let mut out = Vec::new();
        for tok in seg.tokens.get(ci + 1..).unwrap_or(&[]) {
            let raw = tok.text.trim();
            if let Some(var) = raw.strip_prefix('@').filter(|s| is_var_ident(s)) {
                let low = var.to_ascii_lowercase();
                if let Some(vals) = self.multi_vars.get(&low) {
                    for v in vals {
                        out.push(expand_home_prefix(v));
                    }
                } else if let Some(v) = self.vars.get(&low) {
                    out.push(expand_home_prefix(v));
                }
            }
            if raw.contains('$') && !self.multi_vars.is_empty() {
                for (k, vals) in &self.multi_vars {
                    let needle_a = format!("${k}");
                    let needle_b = format!("${{{k}}}");
                    let raw_low = raw.to_ascii_lowercase();
                    if raw_low.contains(&needle_a) || raw_low.contains(&needle_b) {
                        for v in vals {
                            out.push(expand_home_prefix(v));
                        }
                    }
                }
            }
        }
        out
    }

    /// Collapse PowerShell/shell `+` concatenation, `-join`, `-f`, inline
    /// `Join-Path`, and parenthesized expressions across write-segment tokens.
    pub(super) fn concat_candidates(&self, seg: &Segment, ci: usize) -> Vec<String> {
        let mut out = Vec::new();
        let args = seg.tokens.get(ci + 1..).unwrap_or(&[]);
        if args.is_empty() {
            return out;
        }
        let expanded: Vec<String> = args.iter().map(|t| self.expand(&t.text)).collect();
        for tok in &expanded {
            if let Some(c) = collapse_concat_expr(tok) {
                out.push(expand_home_prefix(&c));
            }
        }
        let mut i = 0;
        while i < expanded.len() {
            let cur = expanded[i].trim();
            let has_next_plus = expanded
                .get(i + 1)
                .is_some_and(|n| n.trim() == "+" || n.trim().starts_with('+'));
            if cur.ends_with('+') || has_next_plus {
                let mut acc = String::new();
                let mut j = i;
                while j < expanded.len() {
                    let t = expanded[j].trim();
                    if t == "+" {
                        j += 1;
                        continue;
                    }
                    acc.push_str(&strip_expr_piece(t));
                    j += 1;
                    let cont = t.ends_with('+')
                        || expanded
                            .get(j)
                            .is_some_and(|n| n.trim() == "+" || n.trim().starts_with('+'));
                    if !cont {
                        break;
                    }
                }
                if !acc.is_empty() {
                    out.push(expand_home_prefix(&acc));
                }
                i = j;
                continue;
            }
            i += 1;
        }
        for rendered in super::shell_deobf::eval_ps_format_tokens(&expanded) {
            out.push(expand_home_prefix(&rendered));
        }
        if let Some(joined) = eval_ps_join_tokens(&expanded) {
            out.push(expand_home_prefix(&joined));
        }
        out.extend(extract_ps_join_paths(&expanded));
        out
    }
}
