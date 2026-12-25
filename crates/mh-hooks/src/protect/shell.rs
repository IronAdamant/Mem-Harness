//! Quote-aware shell command guards (`gate waive`, sub-agent `measure`,
//! `~/.config/sigillum/`, `_harness/gate/`, and `brief.protected`).

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;

pub use super::shell_lex::strip_shell_escapes;

#[cfg(test)]
use super::is_sigillum_config_path;
use super::shell_bulk::{
    archive_or_patch_targets, find_delete_targets, git_bulk_command_label,
    is_archive_or_patch_write,
};
use super::shell_classify::{dotnet_receiver_candidate, segment_is_dir_mutation, segment_is_write};
use super::shell_expand::{command_index, expand_segments};
use super::shell_guards::{
    self as guards, check_bulk_protection, check_candidate_path, dir_change, git_effective_cwd,
    repo_is_legatus, robocopy_extra_paths, token_path_value, DirChange,
};
use super::shell_lex::{cmd_stem, expand_home_prefix, unescape_subcmd_token, Segment, Tok};
use super::shell_ps::{extract_ps_encoded, PsEncoded};
use super::shell_script::{extract_script_paths, is_script_interpreter, script_inline_code_for};
use super::shell_vars::{
    pipe_producer_stage, script_forbidden_cli_reason, script_obfuscation_reason,
    shell_obfuscation_reason, PipeStage, VarTable,
};
use super::{norm_abs, spec_lock};
use mh_core::Config;
use std::path::{Path, PathBuf};

/// Detect a shell command invoking `mem-harness gate waive` (person-only in a
/// terminal), skipping leading global flags and without false-positiving on
/// search/commit arguments like `rg "gate waive"`.
pub fn is_shell_gate_waive(cmd: &str) -> bool {
    let (segs, _) = expand_segments(cmd, 0);
    for seg in segs {
        let Some(ci) = command_index(&seg) else {
            continue;
        };
        let stem = cmd_stem(&seg.tokens[ci].text);
        let rest: Vec<String> = seg.tokens[ci + 1..]
            .iter()
            .map(|t| unescape_subcmd_token(&t.text))
            .collect();
        if stem == "mem-harness" && guards::is_mh_gate_waive_args(&rest) {
            return true;
        }
        if stem == "cargo" && guards::is_cargo_run_gate_waive(&rest) {
            return true;
        }
        if is_script_interpreter(&stem) {
            if let Some(code) = script_inline_code_for(&stem, &seg.tokens[ci + 1..]) {
                if script_forbidden_cli_reason(&code, false)
                    .is_some_and(|r| r.contains("gate waive"))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn segment_is_measure(seg: &Segment) -> bool {
    let Some(ci) = command_index(seg) else {
        return false;
    };
    let stem = cmd_stem(&seg.tokens[ci].text);
    let rest_lower: Vec<String> = seg.tokens[ci + 1..]
        .iter()
        .map(|t| unescape_subcmd_token(&t.text))
        .collect();
    if stem == "mem-harness" && guards::is_mh_measure_args(&rest_lower) {
        return true;
    }
    if stem == "cargo" {
        return spec_lock::is_cargo_run_measure(&rest_lower);
    }
    false
}

/// Check a shell command for prohibited operations:
/// 1. Invoking `mem-harness gate waive` (person-only in a terminal).
/// 2. Deeply nested wrapper expansion (> 3 levels) failing closed.
/// 3. A sub-agent invoking `mem-harness measure` (lead-only).
/// 4. Writing to `<home>/.config/sigillum/` or `_harness/gate/`.
/// 5. Writing/mutating any path matching `brief.protected` or `spec-lock.manifest`.
pub fn shell_command_denial_for(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    cmd: &str,
    harness: Option<&Path>,
    is_subagent: bool,
) -> Option<String> {
    if is_shell_gate_waive(cmd) {
        return Some(
            "mem-harness gate waive is person-only and cannot be run by an agent; ask the user to run it in a terminal.".into(),
        );
    }
    let effective_subagent = is_subagent || mh_core::is_subagent_env();
    let (segs, depth_exceeded) = expand_segments(cmd, 0);
    if depth_exceeded {
        return Some(
            "deeply nested shell wrapper expansion (depth > 3) is blocked by built-in protection; run commands directly without nested wrappers.".into(),
        );
    }
    if effective_subagent && segs.iter().any(segment_is_measure) {
        return Some(
            "mem-harness measure is for the lead only and does not show a sub-agent figures about itself.".into(),
        );
    }
    let mut effective_cwd: PathBuf = if cwd.as_os_str().is_empty() {
        project.to_path_buf()
    } else {
        cwd.to_path_buf()
    };
    let mut dir_stack: Vec<PathBuf> = Vec::new();
    let mut vars = VarTable::default();
    let mut pipe_cands: Vec<String> = Vec::new();
    let mut pipe_is_dir_listing = false;
    let mut saw_dangerous_git_env: Option<String> = None;
    let gate_dir = harness.map(|h| norm_abs(&h.join(crate::verdict::DIR)));

    for raw_seg in &segs {
        if !raw_seg.piped_from_prev {
            pipe_cands.clear();
            pipe_is_dir_listing = false;
        }
        if let Some(reason) = shell_obfuscation_reason(raw_seg) {
            return Some(reason);
        }
        let _ = vars.record_assignments(raw_seg, cfg, project);
        let eff_seg = vars.resolve_segment(raw_seg);
        let seg = &eff_seg;
        let seg_ci = command_index(seg);
        let seg_git_env = guards::segment_dangerous_git_env_assign(raw_seg, command_index(raw_seg))
            .or_else(|| guards::segment_dangerous_git_env_assign(seg, seg_ci));
        if let Some(ref var) = seg_git_env {
            saw_dangerous_git_env = Some(var.clone());
        }
        if let Some(ci) = seg_ci {
            let stem = cmd_stem(&seg.tokens[ci].text);
            if stem == "git" {
                if let Some(var) = seg_git_env.as_deref().or(saw_dangerous_git_env.as_deref()) {
                    return Some(format!(
                        "git invocation with dangerous environment variable `{var}` is blocked by built-in protection (code-execution/config injection)."
                    ));
                }
                if let Some(reason) = guards::git_dangerous_config_reason(&seg.tokens[ci + 1..]) {
                    return Some(reason);
                }
            }
            let raw_args: Vec<String> = seg.tokens[ci + 1..]
                .iter()
                .map(|t| t.text.clone())
                .collect();
            let rest_lower: Vec<String> =
                raw_args.iter().map(|s| unescape_subcmd_token(s)).collect();
            if stem == "mem-harness" && guards::is_mh_gate_waive_args(&rest_lower) {
                return Some(
                    "mem-harness gate waive is person-only and cannot be run by an agent; ask the user to run it in a terminal.".into(),
                );
            }
            if effective_subagent
                && stem == "mem-harness"
                && guards::is_mh_measure_args(&rest_lower)
            {
                return Some(
                    "mem-harness measure is for the lead only and does not show a sub-agent figures about itself.".into(),
                );
            }
            if let Some(reason) =
                spec_lock::forbidden_cli_reason(&stem, &rest_lower, effective_subagent)
            {
                return Some(reason);
            }
            if effective_subagent
                && stem == "cargo"
                && guards::is_cargo_run_cmd(&rest_lower)
                && !guards::cargo_targets_other_crate(
                    rest_lower
                        .iter()
                        .position(|t| t == "--")
                        .map_or(&rest_lower, |dd| &rest_lower[..dd]),
                    "legatus",
                )
                && repo_is_legatus(&effective_cwd, project)
            {
                return Some(
                    "legatus is strictly lead-only and cannot be invoked by a sub-agent.".into(),
                );
            }
            if is_script_interpreter(&stem) {
                if let Some(code) = script_inline_code_for(&stem, &seg.tokens[ci + 1..]) {
                    if let Some(reason) = script_forbidden_cli_reason(&code, effective_subagent) {
                        return Some(reason);
                    }
                    if let Some(reason) = script_obfuscation_reason(&code) {
                        return Some(reason);
                    }
                }
            }
            if let Some(reason) = crate::reuse::check_shell_resume(cfg, harness, &stem, &raw_args) {
                return Some(reason);
            }
            if matches!(stem.as_str(), "powershell" | "pwsh") {
                match extract_ps_encoded(&seg.tokens[ci + 1..]) {
                    PsEncoded::Undecodable => {
                        return Some(
                            "PowerShell -EncodedCommand with an undecodable or missing payload is blocked by built-in protection; pass plain readable commands.".into(),
                        );
                    }
                    PsEncoded::Decoded {
                        obfuscated: true, ..
                    } => {
                        return Some(
                            "PowerShell -EncodedCommand containing obfuscated or dynamic execution is blocked by built-in protection; pass plain readable commands.".into(),
                        );
                    }
                    PsEncoded::Decoded { .. } | PsEncoded::None => {}
                }
            }
        }
        if let Some(dc) = dir_change(seg) {
            match dc {
                DirChange::Cd(dir) => {
                    let p = PathBuf::from(expand_home_prefix(&vars.expand(&dir)));
                    effective_cwd = if p.is_absolute() {
                        p
                    } else {
                        effective_cwd.join(p)
                    };
                }
                DirChange::Pushd(dir) => {
                    dir_stack.push(effective_cwd.clone());
                    let p = PathBuf::from(expand_home_prefix(&vars.expand(&dir)));
                    effective_cwd = if p.is_absolute() {
                        p
                    } else {
                        effective_cwd.join(p)
                    };
                }
                DirChange::Popd => {
                    if let Some(prev) = dir_stack.pop() {
                        effective_cwd = prev;
                    }
                }
            }
            continue;
        }
        let dynamic_ps_call = seg.ps_call_op
            && command_index(seg).is_some_and(|ci| {
                let t = seg.tokens[ci].text.as_str();
                t.contains('$') || t.contains('+')
            });
        if !segment_is_write(seg) && !dynamic_ps_call {
            match pipe_producer_stage(seg) {
                PipeStage::Preserve => {}
                PipeStage::Clear => {
                    pipe_cands.clear();
                    pipe_is_dir_listing = false;
                }
                PipeStage::Produced {
                    cands,
                    is_dir_listing,
                } => {
                    pipe_cands = cands.into_iter().map(|c| vars.expand(&c)).collect();
                    pipe_is_dir_listing = is_dir_listing;
                }
            }
            continue;
        }
        // C2-CB-3: when `.sigillum/spec-lock.manifest` exists and is damaged,
        // fail closed on ALL mutating shell commands.
        if let Some(reason) = spec_lock::damaged_denial(project) {
            return Some(reason);
        }
        let (cwd_repo_root, _) =
            mh_core::project::file_root(Path::new("."), &effective_cwd, project);
        if let Some(reason) = spec_lock::damaged_denial(&cwd_repo_root) {
            return Some(reason);
        }
        let seg_low = seg
            .tokens
            .iter()
            .map(|t| vars.expand(&t.text).to_ascii_lowercase().replace('\\', "/"))
            .collect::<Vec<_>>()
            .join(" ");
        if seg_low.contains(".config/sigillum") || seg_low.contains("allowed_signers") {
            return Some(
                "writes under ~/.config/sigillum/ (the user's signers file) are blocked by built-in protection; only the user may edit allowed_signers.".into(),
            );
        }
        if seg_low.contains("_harness/gate/")
            || seg_low.ends_with("_harness/gate")
            || seg_low.contains("gate/waivers")
            || seg_low.contains("gate/verdicts")
            || gate_dir
                .as_deref()
                .is_some_and(|g| !g.is_empty() && seg_low.contains(g))
        {
            return Some(
                "writes to mem-harness gate records/waivers are blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
            );
        }
        let ci = command_index(seg).unwrap_or(0);
        let stem = seg
            .tokens
            .get(ci)
            .map(|t| cmd_stem(&t.text))
            .unwrap_or_default();
        let args = seg.tokens.get(ci + 1..).unwrap_or(&[]);
        let seg_cwd = if stem == "git" {
            git_effective_cwd(&effective_cwd, args)
        } else {
            effective_cwd.clone()
        };
        let mut cands: Vec<String> = Vec::new();
        if seg.piped_from_prev && !pipe_cands.is_empty() {
            cands.extend(pipe_cands.iter().cloned());
        }
        if stem == "git" {
            if let Some((sub, tail)) = guards::git_subcommand_and_tail(args) {
                let (repo_root, _) = mh_core::project::file_root(Path::new("."), &seg_cwd, project);
                if let Some(what) = git_bulk_command_label(&sub, tail) {
                    if let Some(reason) = check_bulk_protection(cfg, &repo_root, project, what) {
                        return Some(reason);
                    }
                }
                let git_paths = guards::git_pathspec_cands(&sub, tail);
                if sub == "clean"
                    && !guards::git_clean_is_dry_run_only(tail)
                    && git_paths.is_empty()
                {
                    cands.push(".".to_string());
                } else {
                    cands.extend(git_paths);
                }
            }
            for tok in seg.tokens.iter().filter(|t| t.after_redir) {
                if let Some(cand) = token_path_value(tok) {
                    cands.push(cand);
                }
            }
        } else if is_archive_or_patch_write(&stem, args) {
            cands.extend(archive_or_patch_targets(&stem, args));
            for tok in seg.tokens.iter().filter(|t| t.after_redir) {
                if let Some(cand) = token_path_value(tok) {
                    cands.push(cand);
                }
            }
        } else if stem == "find" {
            if let Some(roots) = find_delete_targets(args) {
                cands.extend(roots);
            }
            for tok in seg.tokens.iter().filter(|t| t.after_redir) {
                if let Some(cand) = token_path_value(tok) {
                    cands.push(cand);
                }
            }
        } else {
            for (idx, tok) in seg.tokens.iter().enumerate() {
                if idx <= ci && !tok.after_redir {
                    continue;
                }
                if let Some(cand) = token_path_value(tok) {
                    cands.push(cand);
                }
                let exp = vars.expand(&tok.text);
                if exp != tok.text {
                    let exp_tok = Tok {
                        text: exp,
                        after_redir: tok.after_redir,
                    };
                    if let Some(cand) = token_path_value(&exp_tok) {
                        cands.push(cand);
                    }
                }
            }
        }
        if stem == "robocopy" {
            cands.extend(robocopy_extra_paths(args));
        }
        if is_script_interpreter(&stem) {
            if let Some(code) = script_inline_code_for(&stem, args) {
                cands.extend(extract_script_paths(&code));
            }
        }
        cands.extend(vars.concat_candidates(seg, ci));
        cands.extend(vars.splat_and_multi_candidates(raw_seg, command_index(raw_seg).unwrap_or(0)));
        cands.extend(vars.splat_and_multi_candidates(seg, ci));
        let raw_cmd = seg.tokens.get(ci).map(|t| t.text.as_str()).unwrap_or("");
        if let Some(recv) = dotnet_receiver_candidate(raw_cmd, args) {
            cands.push(expand_home_prefix(&recv));
        }
        let dir_mut = segment_is_dir_mutation(raw_cmd, &stem, args)
            || (seg.piped_from_prev && pipe_is_dir_listing);
        for raw_cand in cands {
            let expanded = vars.expand(&raw_cand);
            for cand in [raw_cand, expanded] {
                if let Some(reason) =
                    check_candidate_path(cfg, project, &seg_cwd, harness, dir_mut, &cand)
                {
                    return Some(reason);
                }
            }
        }
        if vars.has_protected_indirection(raw_seg) || vars.has_protected_indirection(seg) {
            return Some(
                "shell write using variable/concatenation indirection after referencing a protected path is blocked (fail-closed).".into(),
            );
        }
    }
    None
}

/// Convenience wrapper for [`shell_command_denial_for`] with default config.
pub fn shell_command_denial(cmd: &str, harness: Option<&Path>) -> Option<String> {
    shell_command_denial_for(
        &Config::builtin(),
        Path::new("."),
        Path::new("."),
        cmd,
        harness,
        false,
    )
}
