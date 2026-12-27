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
    is_archive_or_patch_write, sed_write_targets,
};
use super::shell_classify::{dotnet_receiver_candidate, segment_is_dir_mutation, segment_is_write};
use super::shell_expand::{command_index, env_prefix_effective_cwd, expand_segments};
use super::shell_guards::{
    self as guards, check_bulk_protection, check_candidate_path, dir_change, git_effective_cwd,
    repo_is_legatus, robocopy_extra_paths, token_path_value, DirChange,
};
use super::shell_lex::{
    cmd_stem, expand_home_prefix, strip_posix_backslash_escapes, unescape_subcmd_token, Segment,
    Tok,
};
use super::shell_ps::{extract_ps_encoded, PsEncoded};
use super::shell_script::{
    contains_word_prefix, extract_script_paths_bounded, is_script_interpreter,
    script_code_is_dir_mut, script_code_is_write, script_inline_code_for,
};
use super::shell_vars::{
    pipe_producer_stage, script_forbidden_cli_reason, script_obfuscation_reason,
    shell_obfuscation_reason, PipeStage, VarTable,
};
use super::{norm_abs, spec_lock};
use mh_core::Config;
use std::path::{Path, PathBuf};

/// Maximum nested local script/Makefile hop depth; deeper script chains fail closed.
const MAX_SCRIPT_DEPTH: usize = 3;
/// Maximum local script size inspected before failing closed (`P0-M1`).
const MAX_SCRIPT_BYTES: usize = 128 * 1024;

enum ScriptRead {
    Ok(String),
    Oversized,
    SpecialFile,
    Unreadable,
    Missing,
}

#[derive(Default)]
struct PipeExecState {
    files: Vec<String>,
    has_text_producer: bool,
    uninspectable: bool,
}

fn script_depth_exceeded_denial() -> String {
    "deeply nested local script execution (depth > 3) is blocked by built-in protection; run commands directly without nested script chains.".into()
}

fn script_oversized_denial() -> String {
    "local script exceeds inspection size limit (128 KiB) and is blocked by built-in protection; split or run commands directly.".into()
}

fn script_special_file_denial() -> String {
    "executing or reading a non-regular special file (FIFO, socket, or device) as a script is blocked by built-in protection.".into()
}

fn script_too_many_paths_denial() -> String {
    "script contains >512 distinct path candidates and is blocked fail-closed when protections are active; split into smaller commands.".into()
}

pub(crate) fn has_repo_protections(cfg: &Config, project: &Path, cwd: &Path) -> bool {
    if !cfg.brief.protected.is_empty()
        || std::fs::symlink_metadata(project.join(spec_lock::SPEC_LOCK_MANIFEST)).is_ok()
        || std::fs::symlink_metadata(project.join(spec_lock::ALLOWLIST_JSON)).is_ok()
    {
        return true;
    }
    let (cwd_repo_root, _) = mh_core::project::file_root(Path::new("."), cwd, project);
    if std::fs::symlink_metadata(cwd_repo_root.join(spec_lock::SPEC_LOCK_MANIFEST)).is_ok()
        || std::fs::symlink_metadata(cwd_repo_root.join(spec_lock::ALLOWLIST_JSON)).is_ok()
    {
        return true;
    }
    if cwd_repo_root != project {
        if let Ok(repo_cfg) = Config::load(&cwd_repo_root) {
            if !repo_cfg.brief.protected.is_empty() {
                return true;
            }
        }
    }
    false
}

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
    shell_command_denial_depth(cfg, project, cwd, cmd, harness, is_subagent, 0)
}

fn shell_command_denial_depth(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    cmd: &str,
    harness: Option<&Path>,
    is_subagent: bool,
    script_depth: usize,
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
    let mut prev_cwd: Option<PathBuf> = None;
    let mut subshell_cwd_stack: Vec<(PathBuf, Option<PathBuf>, Vec<PathBuf>)> = Vec::new();
    let mut cur_subshell_depth: usize = 0;
    let mut vars = VarTable::default();
    let mut pipe_cands: Vec<String> = Vec::new();
    let mut pipe_is_dir_listing = false;
    let mut pipe_obfuscated = false;
    let mut pipe_exec = PipeExecState::default();
    let mut saw_dangerous_git_env: Option<String> = None;
    let gate_dir = harness.map(|h| norm_abs(&h.join(crate::verdict::DIR)));

    for raw_seg in &segs {
        // Restore outer shell cwd whenever subshell nesting unwinds (including
        // between sibling subshells `(cd /tmp) && (rm ...)`).
        while cur_subshell_depth > raw_seg.min_depth_before {
            if let Some((saved_cwd, saved_prev, saved_stack)) = subshell_cwd_stack.pop() {
                effective_cwd = saved_cwd;
                prev_cwd = saved_prev;
                dir_stack = saved_stack;
            }
            cur_subshell_depth -= 1;
        }
        while cur_subshell_depth < raw_seg.subshell_depth {
            subshell_cwd_stack.push((effective_cwd.clone(), prev_cwd.clone(), dir_stack.clone()));
            cur_subshell_depth += 1;
        }
        if !raw_seg.piped_from_prev {
            pipe_cands.clear();
            pipe_is_dir_listing = false;
            pipe_obfuscated = false;
            pipe_exec = PipeExecState::default();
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
                    let old = effective_cwd.clone();
                    let p = PathBuf::from(expand_home_prefix(&vars.expand(&dir)));
                    effective_cwd = if p.is_absolute() {
                        p
                    } else {
                        effective_cwd.join(p)
                    };
                    prev_cwd = Some(old);
                }
                DirChange::OldPwd => {
                    if let Some(prev) = prev_cwd.replace(effective_cwd.clone()) {
                        effective_cwd = prev;
                    }
                }
                DirChange::Pushd(dir) => {
                    dir_stack.push(effective_cwd.clone());
                    let old = effective_cwd.clone();
                    let p = PathBuf::from(expand_home_prefix(&vars.expand(&dir)));
                    effective_cwd = if p.is_absolute() {
                        p
                    } else {
                        effective_cwd.join(p)
                    };
                    prev_cwd = Some(old);
                }
                DirChange::Popd => {
                    if let Some(prev) = dir_stack.pop() {
                        prev_cwd = Some(effective_cwd);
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
        let env_cwd = seg_ci.map_or_else(
            || effective_cwd.clone(),
            |ci| env_prefix_effective_cwd(&effective_cwd, seg, ci, &vars),
        );
        // Inspect nested local script/Makefile execution (`sh ./helper.sh`,
        // `sh < ./helper.sh`, `cat ./helper.sh | sh`, `python3 ./helper.py`,
        // `python3 -m <local_mod>`, `python3 < ./helper.py`, `./helper.sh`,
        // `source ./helper.sh`, `make`) up to `MAX_SCRIPT_DEPTH` (failing closed
        // on deeper chains) before skipping non-write segments.
        if let Some(reason) = check_local_script_execution(
            cfg,
            project,
            &env_cwd,
            seg,
            &vars,
            &pipe_exec,
            harness,
            effective_subagent,
            gate_dir.as_deref(),
            script_depth,
        ) {
            return Some(reason);
        }
        // Fail closed on obfuscating pipeline filters (`rev`, alphabetic `tr`)
        // piped into `xargs` or a mutator/shell segment.
        if seg.piped_from_prev && pipe_obfuscated {
            let is_xargs_or_exec = command_index(seg).is_some_and(|ci| {
                let st = cmd_stem(&seg.tokens[ci].text);
                st == "xargs"
                    || matches!(
                        st.as_str(),
                        "sh" | "bash" | "zsh" | "dash" | "ksh" | "pwsh" | "powershell"
                    )
                    || is_script_interpreter(&st)
            });
            if segment_is_write(seg) || is_xargs_or_exec {
                return Some(
                    "obfuscated pipeline transform (`rev`/`tr`) piped into mutating/exec stage is blocked by built-in protection; pass plain readable paths.".into(),
                );
            }
        }
        record_pipe_exec_stage(&mut pipe_exec, seg, &vars);
        if !segment_is_write(seg) && !dynamic_ps_call {
            if let Some(ci) = command_index(seg) {
                let st = cmd_stem(&seg.tokens[ci].text);
                if st == "rev" {
                    pipe_obfuscated = true;
                    pipe_cands = pipe_cands
                        .into_iter()
                        .map(|c| c.chars().rev().collect())
                        .collect();
                    continue;
                }
                if st == "tr" && tr_is_obfuscating(&seg.tokens[ci + 1..]) {
                    pipe_obfuscated = true;
                    continue;
                }
            }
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
            git_effective_cwd(&env_cwd, args, &vars)
        } else {
            env_cwd.clone()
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
                    if tok.unquoted_backslash {
                        if let Some(unesc) = strip_posix_backslash_escapes(&cand) {
                            cands.push(unesc);
                        }
                    }
                    cands.push(cand);
                }
                let exp = vars.expand(&tok.text);
                if exp != tok.text {
                    let exp_tok = Tok {
                        text: exp,
                        after_redir: tok.after_redir,
                        after_stdin_redir: tok.after_stdin_redir,
                        unquoted_backslash: tok.unquoted_backslash,
                    };
                    if let Some(cand) = token_path_value(&exp_tok) {
                        if exp_tok.unquoted_backslash {
                            if let Some(unesc) = strip_posix_backslash_escapes(&cand) {
                                cands.push(unesc);
                            }
                        }
                        cands.push(cand);
                    }
                }
            }
        }
        if stem == "curl" {
            if let Some(reason) = check_curl_config_files(
                cfg,
                project,
                &seg_cwd,
                args,
                &vars,
                harness,
                effective_subagent,
            ) {
                return Some(reason);
            }
        }
        if stem == "robocopy" {
            cands.extend(robocopy_extra_paths(args));
        }
        if matches!(stem.as_str(), "sed" | "gsed") {
            cands.extend(sed_write_targets(args));
        }
        if is_script_interpreter(&stem) {
            if let Some(code) = script_inline_code_for(&stem, args) {
                if script_has_process_exec_cue(&code.to_ascii_lowercase()) {
                    if let Some(reason) = check_script_process_exec_targets(
                        cfg,
                        project,
                        &seg_cwd,
                        &code,
                        harness,
                        effective_subagent,
                        gate_dir.as_deref(),
                        script_depth,
                        None,
                    ) {
                        return Some(reason);
                    }
                }
                let (script_paths, overflowed) = extract_script_paths_bounded(&code);
                if overflowed
                    && (has_repo_protections(cfg, project, &seg_cwd) || effective_subagent)
                {
                    return Some(script_too_many_paths_denial());
                }
                cands.extend(script_paths);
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

fn tr_is_obfuscating(args: &[Tok]) -> bool {
    let sets: Vec<&str> = args
        .iter()
        .map(|t| t.text.trim())
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .collect();
    if sets.len() < 2 {
        return false;
    }
    // Delimiter-only transforms like `tr '\n' '\0'` or `tr ' ' '\n'` are benign;
    // alphabetic range/character substitution obfuscates paths.
    sets.iter().any(|s| {
        s.contains("a-z")
            || s.contains("A-Z")
            || s.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 4
    })
}

fn resolve_regular_file(path: &Path) -> Option<PathBuf> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let canon = std::fs::canonicalize(path).ok()?;
        let cm = std::fs::symlink_metadata(&canon).ok()?;
        if !cm.file_type().is_file() {
            return None;
        }
        Some(canon)
    } else if meta.file_type().is_file() {
        Some(path.to_path_buf())
    } else {
        None
    }
}

fn has_binary_exec_magic(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"\x7fELF") || bytes.starts_with(b"MZ") {
        return true;
    }
    if bytes.len() >= 4 {
        return matches!(
            &bytes[..4],
            [0xfe, 0xed, 0xfa, 0xce]
                | [0xfe, 0xed, 0xfa, 0xcf]
                | [0xce, 0xfa, 0xed, 0xfe]
                | [0xcf, 0xfa, 0xed, 0xfe]
                | [0xca, 0xfe, 0xba, 0xbe]
                | [0xbe, 0xba, 0xfe, 0xca]
                | [0xca, 0xfe, 0xba, 0xbf]
                | [0xbf, 0xba, 0xfe, 0xca]
        );
    }
    false
}

fn file_starts_with_binary_magic(path: &Path) -> bool {
    use std::io::Read;
    let Some(target) = resolve_regular_file(path) else {
        return false;
    };
    let Ok(mut f) = std::fs::File::open(target) else {
        return false;
    };
    let mut head = [0u8; 4];
    let Ok(n) = f.read(&mut head) else {
        return false;
    };
    has_binary_exec_magic(&head[..n])
}

fn file_starts_with_shebang(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 2];
    matches!(f.read(&mut head), Ok(2)) && &head == b"#!"
}

fn is_dev_null_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s == "/dev/null"
        || (cfg!(windows) && s.eq_ignore_ascii_case("NUL"))
        || std::fs::canonicalize(path)
            .ok()
            .is_some_and(|c| c == Path::new("/dev/null"))
}

fn read_regular_script_bounded(path: &Path) -> ScriptRead {
    use std::io::Read;
    if is_dev_null_path(path) {
        return ScriptRead::Missing;
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(_) => return ScriptRead::Missing,
    };
    let target = if meta.file_type().is_symlink() {
        let Ok(canon) = std::fs::canonicalize(path) else {
            return ScriptRead::Missing;
        };
        if canon == Path::new("/dev/null") {
            return ScriptRead::Missing;
        }
        let Ok(cm) = std::fs::symlink_metadata(&canon) else {
            return ScriptRead::Missing;
        };
        if cm.file_type().is_dir() {
            return ScriptRead::Missing;
        }
        if !cm.file_type().is_file() {
            return ScriptRead::SpecialFile;
        }
        canon
    } else if meta.file_type().is_dir() {
        return ScriptRead::Missing;
    } else if !meta.file_type().is_file() {
        return ScriptRead::SpecialFile;
    } else {
        path.to_path_buf()
    };
    let Ok(file) = std::fs::File::open(target) else {
        return ScriptRead::Unreadable;
    };
    let mut buf = Vec::new();
    if file
        .take((MAX_SCRIPT_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .is_err()
    {
        return ScriptRead::Unreadable;
    }
    if buf.len() > MAX_SCRIPT_BYTES {
        return ScriptRead::Oversized;
    }
    ScriptRead::Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn check_curl_config_files(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    args: &[Tok],
    vars: &VarTable,
    harness: Option<&Path>,
    effective_subagent: bool,
) -> Option<String> {
    let mut cfg_args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let t = args[i].text.trim();
        if matches!(t, "-K" | "--config") {
            if let Some(next) = args.get(i + 1) {
                cfg_args.push(vars.expand(next.text.trim()));
            }
            i += 2;
            continue;
        }
        if let Some(v) = t
            .strip_prefix("--config=")
            .or_else(|| t.strip_prefix("-K").filter(|s| !s.is_empty()))
        {
            cfg_args.push(vars.expand(v.trim()));
        }
        i += 1;
    }
    if cfg_args.is_empty() {
        return None;
    }
    let fail_closed = has_repo_protections(cfg, project, cwd) || effective_subagent;
    for raw in cfg_args {
        if raw.is_empty() || raw == "-" {
            if fail_closed {
                return Some(
                    "curl `-K -` / `--config -` reading write targets from stdin is blocked when protections are active; pass explicit `-o` paths.".into(),
                );
            }
            continue;
        }
        let path = resolve_local_path(cwd, &raw);
        match read_regular_script_bounded(&path) {
            ScriptRead::SpecialFile => return Some(script_special_file_denial()),
            ScriptRead::Oversized => return Some(script_oversized_denial()),
            ScriptRead::Missing | ScriptRead::Unreadable => {
                if fail_closed {
                    return Some(format!(
                        "curl config file `{raw}` could not be inspected and is blocked fail-closed when protections are active."
                    ));
                }
            }
            ScriptRead::Ok(body) => {
                let (paths, overflowed) = extract_script_paths_bounded(&body);
                if overflowed && fail_closed {
                    return Some(script_too_many_paths_denial());
                }
                for cand in paths {
                    if let Some(reason) =
                        check_candidate_path(cfg, project, cwd, harness, true, &cand)
                    {
                        return Some(reason);
                    }
                }
            }
        }
    }
    None
}

fn python_module_and_args(args: &[Tok]) -> Option<(String, &[Tok])> {
    let mut i = 0;
    while i < args.len() {
        if args[i].after_redir || args[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let t = args[i].text.trim();
        if t == "--" || t == "-" || (!t.starts_with('-') && !t.is_empty()) {
            return None;
        }
        if matches!(t, "-W" | "-X" | "--check-hash-based-pycs") {
            i += 2;
            continue;
        }
        if t == "-m" {
            let mod_name = args.get(i + 1)?.text.trim().to_string();
            return (!mod_name.is_empty()).then_some((mod_name, &args[i + 2..]));
        }
        if t.starts_with('-') && !t.starts_with("--") {
            let body = &t[1..];
            if let Some(m_pos) = body.find('m') {
                if body[..m_pos].bytes().all(|b| {
                    matches!(
                        b,
                        b'b' | b'B'
                            | b'd'
                            | b'E'
                            | b'i'
                            | b'I'
                            | b'O'
                            | b'P'
                            | b'q'
                            | b's'
                            | b'S'
                            | b'u'
                    )
                }) {
                    let after = &body[m_pos + 1..];
                    if !after.is_empty() {
                        return Some((after.to_string(), &args[i + 1..]));
                    }
                    let mod_name = args.get(i + 1)?.text.trim().to_string();
                    return (!mod_name.is_empty()).then_some((mod_name, &args[i + 2..]));
                }
            }
        }
        i += 1;
    }
    None
}

fn extract_pythonpath_entries(seg: &Segment, ci: usize, vars: &VarTable) -> Vec<String> {
    let mut raw_values: Vec<String> = Vec::new();
    for tok in &seg.tokens[..ci.min(seg.tokens.len())] {
        let t = tok.text.trim();
        if let Some((lhs, rhs)) = t.split_once('=') {
            if lhs.trim().eq_ignore_ascii_case("pythonpath") {
                let val = rhs.trim().trim_matches(|c| c == '\'' || c == '"');
                if !val.is_empty() {
                    raw_values.push(vars.expand(val));
                }
            }
        }
    }
    if let Some(v) = vars.vars.get("pythonpath") {
        let trimmed = v.trim();
        if !trimmed.is_empty() && !raw_values.iter().any(|existing| existing == trimmed) {
            raw_values.push(trimmed.to_string());
        }
    }
    let mut dirs = Vec::new();
    for raw in raw_values {
        for p in std::env::split_paths(&raw) {
            let s = p.to_string_lossy().trim().to_string();
            if !s.is_empty() {
                let expanded = expand_home_prefix(&vars.expand(&s));
                if !dirs.contains(&expanded) {
                    dirs.push(expanded);
                }
            }
        }
    }
    dirs
}

struct PyExecCtx<'a> {
    cfg: &'a Config,
    project: &'a Path,
    cwd: &'a Path,
    vars: &'a VarTable,
    harness: Option<&'a Path>,
    effective_subagent: bool,
    gate_dir: Option<&'a str>,
    script_depth: usize,
    fail_closed: bool,
}

fn check_py_inline_snippet(ctx: &PyExecCtx<'_>, code: &str) -> Option<String> {
    if code.trim().is_empty() {
        return None;
    }
    if let Some(reason) = script_forbidden_cli_reason(code, ctx.effective_subagent) {
        return Some(reason);
    }
    if ctx.fail_closed {
        if let Some(reason) = script_obfuscation_reason(code) {
            return Some(reason);
        }
    }
    check_script_file_body(
        ctx.cfg,
        ctx.project,
        ctx.cwd,
        code,
        ctx.harness,
        ctx.effective_subagent,
        ctx.gate_dir,
        ctx.script_depth,
    )
}

fn inspect_pythonpath_dirs(
    ctx: &PyExecCtx<'_>,
    pythonpath_dirs: &[String],
    label: &str,
) -> Option<String> {
    for raw_dir in pythonpath_dirs {
        let dir_path = resolve_local_path(ctx.cwd, raw_dir);
        let rd = match std::fs::read_dir(&dir_path) {
            Ok(rd) => rd,
            Err(_) => {
                if ctx.fail_closed {
                    return Some(format!(
                        "python `{label}` with unreadable, missing, or non-directory PYTHONPATH entry `{raw_dir}` is blocked fail-closed when protections are active."
                    ));
                }
                continue;
            }
        };
        for auto_mod in ["sitecustomize.py", "usercustomize.py"] {
            let full = dir_path.join(auto_mod);
            let (denial, _) = inspect_script_file_as(
                ctx.cfg,
                ctx.project,
                ctx.cwd,
                &full.to_string_lossy(),
                ctx.vars,
                ctx.harness,
                ctx.effective_subagent,
                ctx.gate_dir,
                ctx.script_depth,
                false,
                ctx.fail_closed,
            );
            if denial.is_some() {
                return denial;
            }
        }
        for ent in rd.flatten().take(256) {
            let p = ent.path();
            if p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pth"))
            {
                let (denial, _) = inspect_script_file_as(
                    ctx.cfg,
                    ctx.project,
                    ctx.cwd,
                    &p.to_string_lossy(),
                    ctx.vars,
                    ctx.harness,
                    ctx.effective_subagent,
                    ctx.gate_dir,
                    ctx.script_depth,
                    false,
                    ctx.fail_closed,
                );
                if denial.is_some() {
                    return denial;
                }
            }
        }
    }
    None
}

fn check_python_module_execution(
    ctx: &PyExecCtx<'_>,
    mod_name: &str,
    mod_args: &[Tok],
    pythonpath_dirs: &[String],
) -> Option<String> {
    let mod_low = mod_name.trim().to_ascii_lowercase();
    if let Some(reason) = inspect_pythonpath_dirs(ctx, pythonpath_dirs, &format!("-m {mod_name}")) {
        return Some(reason);
    }

    // 1. Built-in Python archive CLI modules (`python3 -m zipfile` / `python3 -m tarfile`).
    if matches!(mod_low.as_str(), "zipfile" | "tarfile") {
        let mut i = 0;
        while i < mod_args.len() {
            if mod_args[i].after_redir || mod_args[i].after_stdin_redir {
                i += 1;
                continue;
            }
            let t = mod_args[i].text.trim();
            if matches!(t, "-c" | "--create") {
                if let Some(archive) = mod_args.get(i + 1) {
                    let target = ctx.vars.expand(archive.text.trim());
                    if let Some(reason) = check_candidate_path(
                        ctx.cfg,
                        ctx.project,
                        ctx.cwd,
                        ctx.harness,
                        false,
                        &target,
                    ) {
                        return Some(reason);
                    }
                }
                i += 2;
                continue;
            }
            if matches!(t, "-e" | "--extract") {
                // `zipfile -e <zip> <target_dir>`, `tarfile -e <tar> [target_dir]`
                let dir = mod_args
                    .get(i + 2)
                    .filter(|n| !n.after_redir && !n.after_stdin_redir && !n.text.starts_with('-'))
                    .map(|n| ctx.vars.expand(n.text.trim()))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| ".".to_string());
                if let Some(reason) =
                    check_candidate_path(ctx.cfg, ctx.project, ctx.cwd, ctx.harness, true, &dir)
                {
                    return Some(reason);
                }
                i += 2;
                continue;
            }
            i += 1;
        }
    }

    // 2. Stdlib code-execution modules (`timeit`, `pdb`, `code`, `codeop`, `doctest`).
    match mod_low.as_str() {
        "timeit" => {
            let mut snippets = Vec::new();
            let mut after_dd = false;
            let mut i = 0;
            while i < mod_args.len() {
                if mod_args[i].after_redir || mod_args[i].after_stdin_redir {
                    i += 1;
                    continue;
                }
                let t = mod_args[i].text.trim();
                if !after_dd && t == "--" {
                    after_dd = true;
                    i += 1;
                    continue;
                }
                if !after_dd {
                    if matches!(t, "-s" | "--setup") {
                        if let Some(next) = mod_args.get(i + 1) {
                            snippets.push(ctx.vars.expand(next.text.trim()));
                        }
                        i += 2;
                        continue;
                    }
                    if let Some(v) = t
                        .strip_prefix("--setup=")
                        .or_else(|| t.strip_prefix("-s").filter(|s| !s.is_empty()))
                    {
                        snippets.push(ctx.vars.expand(v.trim()));
                        i += 1;
                        continue;
                    }
                    if matches!(t, "-n" | "--number" | "-r" | "--repeat" | "-u" | "--unit") {
                        i += 2;
                        continue;
                    }
                    if t.starts_with('-') {
                        i += 1;
                        continue;
                    }
                }
                if !t.is_empty() {
                    snippets.push(ctx.vars.expand(t));
                }
                i += 1;
            }
            if !snippets.is_empty() {
                let body = snippets.join("\n");
                if let Some(reason) = check_py_inline_snippet(ctx, &body) {
                    return Some(reason);
                }
            }
        }
        "pdb" => {
            let mut cmds = Vec::new();
            let mut script_target: Option<String> = None;
            let mut nested_mod: Option<(String, usize)> = None;
            let mut i = 0;
            while i < mod_args.len() {
                if mod_args[i].after_redir || mod_args[i].after_stdin_redir {
                    i += 1;
                    continue;
                }
                let t = mod_args[i].text.trim();
                if matches!(t, "-c" | "--command") {
                    if let Some(next) = mod_args.get(i + 1) {
                        let exp = ctx.vars.expand(next.text.trim());
                        cmds.push(exp.trim_start_matches('!').to_string());
                    }
                    i += 2;
                    continue;
                }
                if let Some(v) = t
                    .strip_prefix("--command=")
                    .or_else(|| t.strip_prefix("-c").filter(|s| !s.is_empty()))
                {
                    let exp = ctx.vars.expand(v.trim());
                    cmds.push(exp.trim_start_matches('!').to_string());
                    i += 1;
                    continue;
                }
                if t == "-m" {
                    if let Some(next) = mod_args.get(i + 1) {
                        nested_mod = Some((ctx.vars.expand(next.text.trim()), i + 2));
                    }
                    break;
                }
                if t.starts_with('-') {
                    i += 1;
                    continue;
                }
                if !t.is_empty() {
                    script_target = Some(t.to_string());
                    break;
                }
                i += 1;
            }
            if !cmds.is_empty() {
                let body = cmds.join("\n");
                if let Some(reason) = check_py_inline_snippet(ctx, &body) {
                    return Some(reason);
                }
            }
            if let Some((inner_mod, start_idx)) = nested_mod {
                if ctx.script_depth >= MAX_SCRIPT_DEPTH {
                    return Some(script_depth_exceeded_denial());
                }
                let deeper = PyExecCtx {
                    script_depth: ctx.script_depth + 1,
                    ..*ctx
                };
                if let Some(reason) = check_python_module_execution(
                    &deeper,
                    &inner_mod,
                    mod_args.get(start_idx..).unwrap_or(&[]),
                    pythonpath_dirs,
                ) {
                    return Some(reason);
                }
            }
            if let Some(file_arg) = script_target {
                let (denial, _) = inspect_script_file_as(
                    ctx.cfg,
                    ctx.project,
                    ctx.cwd,
                    &file_arg,
                    ctx.vars,
                    ctx.harness,
                    ctx.effective_subagent,
                    ctx.gate_dir,
                    ctx.script_depth,
                    false,
                    ctx.fail_closed,
                );
                if denial.is_some() {
                    return denial;
                }
            }
        }
        "code" | "codeop" => {
            let snippets: Vec<String> = mod_args
                .iter()
                .filter(|t| !t.after_redir && !t.after_stdin_redir)
                .map(|t| t.text.trim())
                .filter(|t| !t.is_empty() && !t.starts_with('-'))
                .map(|t| ctx.vars.expand(t))
                .collect();
            if !snippets.is_empty() {
                if let Some(reason) = check_py_inline_snippet(ctx, &snippets.join("\n")) {
                    return Some(reason);
                }
            }
        }
        "doctest" => {
            let mut i = 0;
            while i < mod_args.len() {
                if mod_args[i].after_redir || mod_args[i].after_stdin_redir {
                    i += 1;
                    continue;
                }
                let t = mod_args[i].text.trim();
                if matches!(t, "-o" | "--option") {
                    i += 2;
                    continue;
                }
                if t.starts_with('-') || t.is_empty() {
                    i += 1;
                    continue;
                }
                let (denial, _) = inspect_script_file_as(
                    ctx.cfg,
                    ctx.project,
                    ctx.cwd,
                    t,
                    ctx.vars,
                    ctx.harness,
                    ctx.effective_subagent,
                    ctx.gate_dir,
                    ctx.script_depth,
                    false,
                    ctx.fail_closed,
                );
                if denial.is_some() {
                    return denial;
                }
                i += 1;
            }
        }
        "trace" => {
            let mut i = 0;
            while i < mod_args.len() {
                if mod_args[i].after_redir || mod_args[i].after_stdin_redir {
                    i += 1;
                    continue;
                }
                let t = mod_args[i].text.trim();
                if matches!(t, "-f" | "--file") {
                    if let Some(next) = mod_args.get(i + 1) {
                        let out_p = ctx.vars.expand(next.text.trim());
                        if let Some(reason) = check_candidate_path(
                            ctx.cfg,
                            ctx.project,
                            ctx.cwd,
                            ctx.harness,
                            false,
                            &out_p,
                        ) {
                            return Some(reason);
                        }
                    }
                    i += 2;
                    continue;
                }
                if matches!(t, "-C" | "--coverdir") {
                    if let Some(next) = mod_args.get(i + 1) {
                        let out_d = ctx.vars.expand(next.text.trim());
                        if let Some(reason) = check_candidate_path(
                            ctx.cfg,
                            ctx.project,
                            ctx.cwd,
                            ctx.harness,
                            true,
                            &out_d,
                        ) {
                            return Some(reason);
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some(v) = t
                    .strip_prefix("--file=")
                    .or_else(|| t.strip_prefix("-f").filter(|s| !s.is_empty()))
                {
                    let out_p = ctx.vars.expand(v.trim());
                    if let Some(reason) = check_candidate_path(
                        ctx.cfg,
                        ctx.project,
                        ctx.cwd,
                        ctx.harness,
                        false,
                        &out_p,
                    ) {
                        return Some(reason);
                    }
                    i += 1;
                    continue;
                }
                if let Some(v) = t
                    .strip_prefix("--coverdir=")
                    .or_else(|| t.strip_prefix("-C").filter(|s| !s.is_empty()))
                {
                    let out_d = ctx.vars.expand(v.trim());
                    if let Some(reason) = check_candidate_path(
                        ctx.cfg,
                        ctx.project,
                        ctx.cwd,
                        ctx.harness,
                        true,
                        &out_d,
                    ) {
                        return Some(reason);
                    }
                    i += 1;
                    continue;
                }
                if matches!(t, "--ignore-module" | "--ignore-dir") {
                    i += 2;
                    continue;
                }
                if t.starts_with('-') || t.is_empty() {
                    i += 1;
                    continue;
                }
                let (denial, _) = inspect_script_file_as(
                    ctx.cfg,
                    ctx.project,
                    ctx.cwd,
                    t,
                    ctx.vars,
                    ctx.harness,
                    ctx.effective_subagent,
                    ctx.gate_dir,
                    ctx.script_depth,
                    false,
                    ctx.fail_closed,
                );
                if denial.is_some() {
                    return denial;
                }
                break;
            }
        }
        "cprofile" | "profile" => {
            let mut i = 0;
            while i < mod_args.len() {
                if mod_args[i].after_redir || mod_args[i].after_stdin_redir {
                    i += 1;
                    continue;
                }
                let t = mod_args[i].text.trim();
                if t == "-o" {
                    if let Some(next) = mod_args.get(i + 1) {
                        let out_p = ctx.vars.expand(next.text.trim());
                        if let Some(reason) = check_candidate_path(
                            ctx.cfg,
                            ctx.project,
                            ctx.cwd,
                            ctx.harness,
                            false,
                            &out_p,
                        ) {
                            return Some(reason);
                        }
                    }
                    i += 2;
                    continue;
                }
                if let Some(v) = t.strip_prefix("-o").filter(|s| !s.is_empty()) {
                    let out_p = ctx.vars.expand(v.trim());
                    if let Some(reason) = check_candidate_path(
                        ctx.cfg,
                        ctx.project,
                        ctx.cwd,
                        ctx.harness,
                        false,
                        &out_p,
                    ) {
                        return Some(reason);
                    }
                    i += 1;
                    continue;
                }
                if t == "-s" {
                    i += 2;
                    continue;
                }
                if t == "-m" {
                    if let Some(next) = mod_args.get(i + 1) {
                        if ctx.script_depth >= MAX_SCRIPT_DEPTH {
                            return Some(script_depth_exceeded_denial());
                        }
                        let deeper = PyExecCtx {
                            script_depth: ctx.script_depth + 1,
                            ..*ctx
                        };
                        let inner_mod = ctx.vars.expand(next.text.trim());
                        if let Some(reason) = check_python_module_execution(
                            &deeper,
                            &inner_mod,
                            mod_args.get(i + 2..).unwrap_or(&[]),
                            pythonpath_dirs,
                        ) {
                            return Some(reason);
                        }
                    }
                    break;
                }
                if t.starts_with('-') || t.is_empty() {
                    i += 1;
                    continue;
                }
                let (denial, _) = inspect_script_file_as(
                    ctx.cfg,
                    ctx.project,
                    ctx.cwd,
                    t,
                    ctx.vars,
                    ctx.harness,
                    ctx.effective_subagent,
                    ctx.gate_dir,
                    ctx.script_depth,
                    false,
                    ctx.fail_closed,
                );
                if denial.is_some() {
                    return denial;
                }
                break;
            }
        }
        "runpy" => {
            if let Some((idx, target_tok)) = mod_args.iter().enumerate().find(|(_, tok)| {
                let t = tok.text.trim();
                !tok.after_redir && !tok.after_stdin_redir && !t.is_empty() && !t.starts_with('-')
            }) {
                let target = ctx.vars.expand(target_tok.text.trim());
                let (denial, _) = inspect_script_file_as(
                    ctx.cfg,
                    ctx.project,
                    ctx.cwd,
                    &target,
                    ctx.vars,
                    ctx.harness,
                    ctx.effective_subagent,
                    ctx.gate_dir,
                    ctx.script_depth,
                    false,
                    ctx.fail_closed,
                );
                if denial.is_some() {
                    return denial;
                }
                if ctx.script_depth >= MAX_SCRIPT_DEPTH {
                    return Some(script_depth_exceeded_denial());
                }
                let deeper = PyExecCtx {
                    script_depth: ctx.script_depth + 1,
                    ..*ctx
                };
                if let Some(reason) = check_python_module_execution(
                    &deeper,
                    &target,
                    mod_args.get(idx + 1..).unwrap_or(&[]),
                    pythonpath_dirs,
                ) {
                    return Some(reason);
                }
            }
        }
        _ => {}
    }

    // 3. Local or `PYTHONPATH` Python module/package on disk
    //    (`python3 -m helper` -> `helper.py` / `helper/__main__.py`).
    let rel_base = mod_name.trim().replace('.', "/");
    if !rel_base.is_empty()
        && !rel_base.starts_with('/')
        && !rel_base.split('/').any(|seg| seg.is_empty() || seg == "..")
    {
        let mut cand_paths = vec![
            format!("{rel_base}.py"),
            format!("{rel_base}/__main__.py"),
            format!("{rel_base}/__init__.py"),
        ];
        if let Some((top, _)) = rel_base.split_once('/') {
            cand_paths.push(format!("{top}/__init__.py"));
        }
        let mut search_roots: Vec<PathBuf> = vec![ctx.cwd.to_path_buf()];
        for raw_dir in pythonpath_dirs {
            let p = resolve_local_path(ctx.cwd, raw_dir);
            if !search_roots.contains(&p) {
                search_roots.push(p);
            }
        }
        for root in &search_roots {
            let mut found_source = false;
            for rel in &cand_paths {
                let full = root.join(rel);
                let (denial, found) = inspect_script_file_as(
                    ctx.cfg,
                    ctx.project,
                    ctx.cwd,
                    &full.to_string_lossy(),
                    ctx.vars,
                    ctx.harness,
                    ctx.effective_subagent,
                    ctx.gate_dir,
                    ctx.script_depth,
                    false,
                    ctx.fail_closed,
                );
                if denial.is_some() {
                    return denial;
                }
                if found {
                    found_source = true;
                }
            }
            if ctx.fail_closed && !found_source {
                let compiled_cands = [
                    root.join(format!("{rel_base}.pyc")),
                    root.join(format!("{rel_base}/__main__.pyc")),
                ];
                if compiled_cands
                    .iter()
                    .any(|p| std::fs::symlink_metadata(p).is_ok())
                {
                    return Some(format!(
                        "python `-m {mod_name}` targets compiled bytecode without inspectable `.py` source (blocked fail-closed)."
                    ));
                }
            }
        }
    }
    None
}

fn resolve_local_path(cwd: &Path, raw: &str) -> PathBuf {
    let exp = expand_home_prefix(raw.trim());
    let p = PathBuf::from(exp);
    if p.is_absolute() {
        p
    } else {
        cwd.join(p)
    }
}

fn stdin_redir_file_args(seg: &Segment) -> Vec<String> {
    seg.tokens
        .iter()
        .filter(|t| t.after_stdin_redir && !t.text.trim().is_empty())
        .map(|t| t.text.trim().to_string())
        .collect()
}

fn is_posix_shell_stem(stem: &str) -> bool {
    matches!(stem, "sh" | "bash" | "zsh" | "dash" | "ksh")
}

fn is_powershell_stem(stem: &str) -> bool {
    matches!(stem, "pwsh" | "powershell")
}

fn is_python_like_stem(stem: &str) -> bool {
    matches!(stem, "python" | "python3" | "python2" | "py")
        || stem.starts_with("python3.")
        || stem.starts_with("python2.")
}

fn has_python_module_flag(args: &[Tok]) -> bool {
    python_module_and_args(args).is_some()
}

fn powershell_file_arg(args: &[Tok]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        if args[i].after_redir || args[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let low = args[i].text.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "-file" | "-f") {
            let next = args.get(i + 1).map(|n| n.text.trim().to_string());
            return next.filter(|s| !s.is_empty() && s != "-");
        }
        if let Some(v) = low
            .starts_with("-file:")
            .then(|| args[i].text.trim()["-file:".len()..].trim())
            .filter(|s| !s.is_empty() && *s != "-")
        {
            return Some(v.to_string());
        }
        i += 1;
    }
    None
}

fn powershell_reads_stdin(args: &[Tok]) -> bool {
    if !matches!(extract_ps_encoded(args), PsEncoded::None) {
        return false;
    }
    if powershell_file_arg(args).is_some() {
        return false;
    }
    if let Some(inline) = super::shell_ps::extract_shell_inline_command("pwsh", args) {
        return inline.trim() == "-";
    }
    true
}

fn first_script_file_arg(stem: &str, args: &[Tok]) -> Option<String> {
    if is_powershell_stem(stem) {
        return powershell_file_arg(args);
    }
    if matches!(stem, "awk" | "gawk" | "mawk" | "nawk") {
        let mut i = 0;
        while i < args.len() {
            if args[i].after_redir || args[i].after_stdin_redir {
                i += 1;
                continue;
            }
            let t = args[i].text.trim();
            if t == "-f" {
                return args.get(i + 1).map(|n| n.text.trim().to_string());
            }
            if let Some(v) = t.strip_prefix("-f").filter(|s| !s.is_empty()) {
                return Some(v.to_string());
            }
            i += 1;
        }
        return None;
    }
    let is_shell = is_posix_shell_stem(stem);
    let is_py = is_python_like_stem(stem);
    let is_lua = stem == "lua" || stem.starts_with("lua5.") || stem.starts_with("luajit");
    let mut i = 0;
    while i < args.len() {
        if args[i].after_redir || args[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let t = args[i].text.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }
        if t == "-" {
            // `-` reads the script from stdin; remaining tokens are script arguments.
            return None;
        }
        if is_shell
            && (t == "-s"
                || (t.starts_with('-')
                    && !t.starts_with("--")
                    && !t.starts_with("-o")
                    && t[1..].contains('s')))
        {
            // `sh -s [args...]` reads commands from stdin; remaining tokens are `$1..`.
            return None;
        }
        if is_py && has_python_module_flag(args) {
            return None;
        }
        if stem == "expect" {
            if t == "-f" {
                return args.get(i + 1).map(|n| n.text.trim().to_string());
            }
            if let Some(v) = t.strip_prefix("-f").filter(|s| !s.is_empty()) {
                return Some(v.to_string());
            }
        }
        if t == "--" {
            let next = args.get(i + 1).map(|n| n.text.trim().to_string());
            return next.filter(|s| !s.is_empty() && s != "-");
        }
        if matches!(
            t,
            "-W" | "-X" | "-I" | "-r" | "-C" | "-o" | "+o" | "-e" | "-c" | "-E" | "--eval"
        ) || (is_lua && t == "-l")
        {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(t.to_string());
    }
    None
}

fn extract_pipe_producer_files(
    stem: &str,
    seg: &Segment,
    args: &[Tok],
    vars: &VarTable,
) -> Vec<String> {
    let mut out: Vec<String> = stdin_redir_file_args(seg)
        .into_iter()
        .map(|s| vars.expand(&s))
        .collect();
    if matches!(stem, "dd" | "gdd") {
        for tok in args {
            let exp = vars.expand(tok.text.trim());
            if let Some(v) = exp.strip_prefix("if=").filter(|s| !s.is_empty()) {
                out.push(v.to_string());
            }
        }
        return out;
    }
    if stem == "openssl" {
        let mut i = 0;
        while i < args.len() {
            let t = args[i].text.trim();
            if t == "-in" {
                if let Some(next) = args.get(i + 1) {
                    let v = vars.expand(next.text.trim());
                    if !v.is_empty() {
                        out.push(v);
                    }
                }
                i += 2;
                continue;
            }
            if let Some(v) = t.strip_prefix("-in=").filter(|s| !s.is_empty()) {
                out.push(vars.expand(v));
            }
            i += 1;
        }
        return out;
    }
    let has_script_flag = matches!(stem, "sed" | "gsed" | "awk" | "gawk" | "mawk" | "nawk")
        && args.iter().any(|t| {
            let s = t.text.trim();
            matches!(s, "-e" | "-f") || s.starts_with("-e") || s.starts_with("-f")
        });
    let mut skipped_inline_script = false;
    let mut after_dd = false;
    let mut i = 0;
    while i < args.len() {
        if args[i].after_redir || args[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let t = args[i].text.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }
        if !after_dd && t == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && t.starts_with('-') {
            let takes_val = match stem {
                "head" | "tail" => matches!(t, "-n" | "-c" | "--lines" | "--bytes"),
                "sed" | "gsed" => matches!(t, "-e" | "-f" | "--expression" | "--file"),
                "awk" | "gawk" | "mawk" | "nawk" => matches!(t, "-F" | "-v" | "-f" | "--file"),
                "cut" => matches!(
                    t,
                    "-d" | "-f"
                        | "-b"
                        | "-c"
                        | "--delimiter"
                        | "--fields"
                        | "--bytes"
                        | "--characters"
                ),
                "nl" => matches!(
                    t,
                    "-b" | "-w" | "-s" | "-v" | "-i" | "-n" | "-d" | "-f" | "-h"
                ),
                "tac" => matches!(t, "-s" | "--separator"),
                "base64" | "gbase64" => {
                    matches!(t, "-i" | "-o" | "-w" | "--input" | "--output" | "--wrap")
                }
                _ => false,
            };
            if matches!(stem, "base64" | "gbase64") && matches!(t, "-i" | "--input") {
                if let Some(next) = args.get(i + 1) {
                    let v = vars.expand(next.text.trim());
                    if !v.is_empty() {
                        out.push(v);
                    }
                }
            }
            i += if takes_val { 2 } else { 1 };
            continue;
        }
        if matches!(stem, "sed" | "gsed" | "awk" | "gawk" | "mawk" | "nawk")
            && !has_script_flag
            && !skipped_inline_script
        {
            skipped_inline_script = true;
            i += 1;
            continue;
        }
        if stem == "tr" {
            // `tr` operands are character sets, not file paths (only stdin redir is a file).
            i += 1;
            continue;
        }
        if t != "-" && !t.starts_with("<<") {
            out.push(vars.expand(t));
        }
        i += 1;
    }
    out
}

fn record_pipe_exec_stage(pipe_exec: &mut PipeExecState, seg: &Segment, vars: &VarTable) {
    let Some(ci) = command_index(seg) else {
        return;
    };
    let stem = cmd_stem(&seg.tokens[ci].text);
    let args = seg.tokens.get(ci + 1..).unwrap_or(&[]);
    if matches!(
        stem.as_str(),
        "echo" | "printf" | "write-output" | "write" | "print"
    ) {
        if !seg.piped_from_prev {
            pipe_exec.has_text_producer = true;
        }
        return;
    }
    let is_verbatim_reader = matches!(
        stem.as_str(),
        "cat" | "head" | "tail" | "tee" | "dd" | "gdd" | "nl"
    );
    let is_transform_reader = matches!(
        stem.as_str(),
        "sed"
            | "gsed"
            | "awk"
            | "gawk"
            | "mawk"
            | "nawk"
            | "tr"
            | "cut"
            | "tac"
            | "rev"
            | "base64"
            | "gbase64"
            | "openssl"
    );
    if is_verbatim_reader {
        let mut files = extract_pipe_producer_files(&stem, seg, args, vars);
        let dd_has_conv = matches!(stem.as_str(), "dd" | "gdd")
            && args
                .iter()
                .any(|t| t.text.to_ascii_lowercase().starts_with("conv="));
        if dd_has_conv || stem == "nl" {
            pipe_exec.uninspectable = true;
        }
        if stem == "tee" {
            // `tee` forwards stdin; only its own `< file` redir (not output file args) is input.
            files = stdin_redir_file_args(seg)
                .into_iter()
                .map(|s| vars.expand(&s))
                .collect();
        }
        if !files.is_empty() {
            pipe_exec.files.extend(files);
        } else if seg.piped_from_prev && !pipe_exec.files.is_empty() {
            // Passthrough filter (`cat helper.sh | head -n 20 | sh`, `cat helper.sh | tee log | sh`):
            // preserve upstream file list.
        } else {
            // e.g. `cat << 'EOF' | sh` or `echo cmd | tee log | sh` (no direct adjacent echo expansion).
            pipe_exec.uninspectable = true;
        }
        return;
    }
    if is_transform_reader {
        let files = extract_pipe_producer_files(&stem, seg, args, vars);
        pipe_exec.files.extend(files);
        pipe_exec.uninspectable = true;
        return;
    }
    // Any other upstream producer (`curl`, `wget`, `python3`, `git`, custom binary) is
    // opaque if piped directly into a shell/interpreter.
    pipe_exec.uninspectable = true;
}

fn script_has_process_exec_cue(code_low: &str) -> bool {
    const EXEC_CUES: &[&str] = &[
        "subprocess",
        "os.system",
        "os.popen",
        "os.exec",
        "os.spawn",
        "execsync",
        "execfilesync",
        "execfile(",
        "spawnsync",
        "child_process",
        "os.execute",
        "io.popen",
        "system(",
        "do shell script",
        "%x(",
        "%x{",
        "%x[",
        "%x<",
        "%x/",
        "%x!",
        "%x|",
        "qx/",
        "qx(",
        "qx{",
        "qx[",
        "qx<",
        "qx!",
        "qx|",
        "popen(",
        "pcntl_exec(",
        "open3",
        "proc_open",
        "shell_exec",
        "passthru",
    ];
    const WORD_EXEC_CUES: &[&str] = &["exec ", "spawn "];
    let norm_low = super::shell_deobf::normalize_script_code(code_low).to_ascii_lowercase();
    [code_low, norm_low.as_str()].iter().any(|c| {
        EXEC_CUES.iter().any(|cue| c.contains(cue))
            || WORD_EXEC_CUES
                .iter()
                .any(|cue| contains_word_prefix(c, cue))
    })
}

fn script_ext_kind(path: &Path) -> Option<bool> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "ps1" | "cmd" | "bat" => Some(true),
        "py" | "pyw" | "js" | "mjs" | "cjs" | "ts" | "rb" | "pl" | "pm" | "php" | "lua" | "tcl"
        | "exp" | "awk" => Some(false),
        _ => None,
    }
}

fn file_is_unix_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn shebang_interp_stem(body: &str) -> Option<String> {
    let shebang_line = body.strip_prefix("#!")?.lines().next()?;
    let mut parts = shebang_line.split_whitespace();
    let interp_raw = parts.next().unwrap_or("");
    let interp_tok = if cmd_stem(interp_raw) == "env" {
        parts
            .find(|p| !p.starts_with('-') && !p.contains('='))
            .unwrap_or("")
    } else {
        interp_raw
    };
    let stem = cmd_stem(interp_tok);
    (!stem.is_empty()).then_some(stem)
}

fn is_non_script_data_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "json"
            | "jsonl"
            | "ndjson"
            | "toml"
            | "yaml"
            | "yml"
            | "lock"
            | "csv"
            | "tsv"
            | "xml"
            | "html"
            | "css"
            | "svg"
            | "md"
            | "markdown"
            | "log"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "ico"
            | "pdf"
            | "zip"
            | "gz"
            | "bz2"
            | "xz"
            | "tar"
            | "wasm"
            | "sqlite"
            | "db"
            | "parquet"
            | "rs"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "cs"
    )
}

#[allow(clippy::too_many_arguments)]
fn check_script_process_exec_targets(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    code: &str,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
    script_depth: usize,
    pre_paths: Option<&[String]>,
) -> Option<String> {
    let norm = super::shell_deobf::normalize_script_code(code);
    let mut mentions_shell = false;
    let mut mentions_non_shell_interp = false;
    for tok in norm.split(|c: char| {
        matches!(
            c,
            '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '=' | ':'
        ) || c.is_whitespace()
    }) {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let st = cmd_stem(t);
        if is_posix_shell_stem(&st)
            || is_powershell_stem(&st)
            || matches!(st.as_str(), "source" | "make" | "gmake")
        {
            mentions_shell = true;
        } else if is_script_interpreter(&st) {
            mentions_non_shell_interp = true;
        }
    }
    let owned_paths;
    let paths: &[String] = match pre_paths {
        Some(p) => p,
        None => {
            let (p, overflowed) = extract_script_paths_bounded(code);
            if overflowed && (has_repo_protections(cfg, project, cwd) || effective_subagent) {
                return Some(script_too_many_paths_denial());
            }
            owned_paths = p;
            &owned_paths
        }
    };
    let mut seen = std::collections::HashSet::new();
    for cand in paths {
        let trimmed = cand.trim();
        if trimmed.is_empty()
            || matches!(trimmed, "." | "..")
            || trimmed.starts_with('-')
            || trimmed.chars().any(char::is_whitespace)
        {
            continue;
        }
        let path = resolve_local_path(cwd, trimmed);
        let Some(reg) = resolve_regular_file(&path) else {
            continue;
        };
        if !seen.insert(reg.clone()) {
            continue;
        }
        if file_starts_with_binary_magic(&reg) {
            continue;
        }
        let ext_kind = script_ext_kind(&reg);
        let has_sb = file_starts_with_shebang(&reg);
        let is_exec = file_is_unix_executable(&reg);
        if ext_kind.is_none()
            && !has_sb
            && !is_exec
            && !mentions_shell
            && !mentions_non_shell_interp
        {
            continue;
        }
        if script_depth >= MAX_SCRIPT_DEPTH {
            return Some(script_depth_exceeded_denial());
        }
        match read_regular_script_bounded(&reg) {
            ScriptRead::Missing => continue,
            ScriptRead::Unreadable => {
                if has_repo_protections(cfg, project, cwd) || effective_subagent {
                    return Some(format!(
                        "nested local script `{}` is unreadable and blocked fail-closed when protections are active.",
                        reg.display()
                    ));
                }
                continue;
            }
            ScriptRead::SpecialFile => return Some(script_special_file_denial()),
            ScriptRead::Oversized => {
                let fail_closed = has_repo_protections(cfg, project, cwd) || effective_subagent;
                if ext_kind.is_some()
                    || has_sb
                    || is_exec
                    || (fail_closed && !is_non_script_data_ext(&reg))
                {
                    return Some(script_oversized_denial());
                }
                continue;
            }
            ScriptRead::Ok(body) => {
                let sb_stem = shebang_interp_stem(&body);
                let is_non_shell = sb_stem
                    .as_deref()
                    .is_some_and(|s| is_script_interpreter(s) && !is_posix_shell_stem(s))
                    || ext_kind == Some(false);
                if is_non_shell {
                    if let Some(reason) = check_script_file_body(
                        cfg,
                        project,
                        cwd,
                        &body,
                        harness,
                        effective_subagent,
                        gate_dir,
                        script_depth + 1,
                    ) {
                        return Some(reason);
                    }
                } else {
                    if let Some(reason) = shell_command_denial_depth(
                        cfg,
                        project,
                        cwd,
                        &body,
                        harness,
                        effective_subagent,
                        script_depth + 1,
                    ) {
                        return Some(reason);
                    }
                    if mentions_non_shell_interp {
                        if let Some(reason) = check_script_file_body(
                            cfg,
                            project,
                            cwd,
                            &body,
                            harness,
                            effective_subagent,
                            gate_dir,
                            script_depth + 1,
                        ) {
                            return Some(reason);
                        }
                    }
                }
            }
        }
    }
    None
}

fn script_file_forbidden_cli_reason(body: &str, effective_subagent: bool) -> Option<String> {
    let lines: Vec<&str> = body
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.is_empty() && !t.starts_with('#') && !t.starts_with("//")
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    const WINDOW: usize = 8;
    for start in 0..lines.len() {
        let end = (start + WINDOW).min(lines.len());
        let chunk = lines[start..end].join("\n");
        if let Some(reason) = script_forbidden_cli_reason(&chunk, effective_subagent) {
            return Some(reason);
        }
        if end == lines.len() {
            break;
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn check_script_file_body(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    body: &str,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
    script_depth: usize,
) -> Option<String> {
    check_script_file_body_with_paths(
        cfg,
        project,
        cwd,
        body,
        harness,
        effective_subagent,
        gate_dir,
        script_depth,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn check_script_file_body_with_paths(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    body: &str,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
    script_depth: usize,
    pre_paths: Option<(&[String], bool)>,
) -> Option<String> {
    if let Some(reason) = script_file_forbidden_cli_reason(body, effective_subagent) {
        return Some(reason);
    }
    let body_low = body.to_ascii_lowercase();
    if !script_code_is_write(&body_low) {
        return None;
    }
    if let Some(reason) = spec_lock::damaged_denial(project) {
        return Some(reason);
    }
    let (cwd_repo_root, _) = mh_core::project::file_root(Path::new("."), cwd, project);
    if let Some(reason) = spec_lock::damaged_denial(&cwd_repo_root) {
        return Some(reason);
    }
    let norm_body = super::shell_deobf::normalize_script_code(body);
    let norm_low = norm_body.to_ascii_lowercase().replace('\\', "/");
    let raw_low = body_low.replace('\\', "/");
    for candidate in [&raw_low, &norm_low] {
        if candidate.contains(".config/sigillum") || candidate.contains("allowed_signers") {
            return Some(
                "script writing under ~/.config/sigillum/ (the user's signers file) is blocked by built-in protection; only the user may edit allowed_signers.".into(),
            );
        }
        if candidate.contains("_harness/gate/")
            || candidate.contains("gate/waivers")
            || candidate.contains("gate/verdicts")
            || gate_dir.is_some_and(|g| !g.is_empty() && candidate.contains(g))
        {
            return Some(
                "script writing to mem-harness gate records/waivers is blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
            );
        }
    }
    let has_protections = has_repo_protections(cfg, project, cwd);
    if has_protections || effective_subagent {
        if let Some(reason) =
            script_obfuscation_reason(body).or_else(|| script_obfuscation_reason(&norm_body))
        {
            return Some(reason);
        }
    }
    let owned_paths;
    let (paths, overflowed): (&[String], bool) = match pre_paths {
        Some(pair) => pair,
        None => {
            let (p, ov) = extract_script_paths_bounded(body);
            owned_paths = p;
            (&owned_paths, ov)
        }
    };
    if overflowed && (has_protections || effective_subagent) {
        return Some(script_too_many_paths_denial());
    }
    let dir_mut = script_code_is_dir_mut(&body_low);
    for cand in paths {
        if let Some(reason) = check_candidate_path(cfg, project, cwd, harness, dir_mut, cand) {
            return Some(reason);
        }
    }
    if script_has_process_exec_cue(&body_low) {
        if let Some(reason) = check_script_process_exec_targets(
            cfg,
            project,
            cwd,
            body,
            harness,
            effective_subagent,
            gate_dir,
            script_depth,
            Some(paths),
        ) {
            return Some(reason);
        }
    }
    None
}

fn extract_makefile_recipes(content: &str, requested_targets: &[String]) -> String {
    let mut target_order: Vec<String> = Vec::new();
    let mut deps_map: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut recipes_map: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut cur_targets: Vec<String> = Vec::new();

    for line in content.lines() {
        if let Some(recipe) = line.strip_prefix('\t') {
            let trimmed = recipe
                .trim_start()
                .trim_start_matches(['@', '-', '+'])
                .trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                for tgt in &cur_targets {
                    recipes_map
                        .entry(tgt.clone())
                        .or_default()
                        .push(trimmed.to_string());
                }
            }
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((lhs, rhs)) = trimmed.split_once(':') {
            if rhs.starts_with('=') || lhs.contains('=') {
                continue;
            }
            let targets: Vec<String> = lhs
                .split_whitespace()
                .filter(|t| !t.starts_with('.'))
                .map(str::to_string)
                .collect();
            let deps: Vec<String> = rhs
                .split('#')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .map(str::to_string)
                .collect();
            for tgt in &targets {
                if !target_order.contains(tgt) {
                    target_order.push(tgt.clone());
                }
                deps_map
                    .entry(tgt.clone())
                    .or_default()
                    .extend(deps.clone());
            }
            cur_targets = targets;
        } else {
            cur_targets.clear();
        }
    }

    let seeds: Vec<String> = if requested_targets.is_empty() {
        target_order.into_iter().take(1).collect()
    } else {
        requested_targets.to_vec()
    };
    let mut visited = std::collections::HashSet::new();
    let mut stack = seeds;
    let mut collected = Vec::new();
    while let Some(tgt) = stack.pop() {
        if !visited.insert(tgt.clone()) {
            continue;
        }
        if let Some(lines) = recipes_map.get(&tgt) {
            collected.extend(lines.iter().cloned());
        }
        if let Some(deps) = deps_map.get(&tgt) {
            for d in deps {
                if recipes_map.contains_key(d) || deps_map.contains_key(d) {
                    stack.push(d.clone());
                }
            }
        }
    }
    collected.join("\n")
}

#[allow(clippy::too_many_arguments)]
fn inspect_script_file_as(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    raw_file: &str,
    vars: &VarTable,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
    script_depth: usize,
    as_shell: bool,
    fail_on_oversized: bool,
) -> (Option<String>, bool) {
    let expanded = vars.expand(raw_file);
    let expanded = strip_posix_backslash_escapes(&expanded).unwrap_or(expanded);
    let script_path = resolve_local_path(cwd, &expanded);
    match read_regular_script_bounded(&script_path) {
        ScriptRead::Missing => (None, false),
        ScriptRead::Unreadable => {
            if fail_on_oversized {
                (
                    Some(format!(
                        "local script `{raw_file}` exists but is unreadable and blocked fail-closed when protections are active."
                    )),
                    true,
                )
            } else {
                (None, true)
            }
        }
        ScriptRead::SpecialFile => (Some(script_special_file_denial()), true),
        ScriptRead::Oversized => {
            let _ = fail_on_oversized;
            (Some(script_oversized_denial()), true)
        }
        ScriptRead::Ok(body) => {
            if script_depth >= MAX_SCRIPT_DEPTH {
                return (Some(script_depth_exceeded_denial()), true);
            }
            let denial = if as_shell {
                shell_command_denial_depth(
                    cfg,
                    project,
                    cwd,
                    &body,
                    harness,
                    effective_subagent,
                    script_depth + 1,
                )
            } else {
                check_script_file_body(
                    cfg,
                    project,
                    cwd,
                    &body,
                    harness,
                    effective_subagent,
                    gate_dir,
                    script_depth + 1,
                )
            };
            (denial, true)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_piped_script_consumer(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    vars: &VarTable,
    pipe_exec: &PipeExecState,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
    script_depth: usize,
    as_shell: bool,
    has_protections: bool,
) -> Option<String> {
    let mut saw_missing = false;
    for f in &pipe_exec.files {
        let (denial, found) = inspect_script_file_as(
            cfg,
            project,
            cwd,
            f,
            vars,
            harness,
            effective_subagent,
            gate_dir,
            script_depth,
            as_shell,
            has_protections || effective_subagent,
        );
        if let Some(reason) = denial {
            return Some(reason);
        }
        if !found {
            saw_missing = true;
        }
    }
    if (pipe_exec.uninspectable
        || saw_missing
        || (pipe_exec.files.is_empty() && !pipe_exec.has_text_producer))
        && (has_protections || effective_subagent)
    {
        return Some(
            "piping an unknown, missing, or transformed stream into a shell/interpreter is blocked by built-in protection; run plain readable scripts or commands directly.".into(),
        );
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn check_local_script_execution(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    seg: &Segment,
    vars: &VarTable,
    pipe_exec: &PipeExecState,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
    script_depth: usize,
) -> Option<String> {
    let ci = command_index(seg)?;
    let raw_cmd = seg.tokens[ci].text.trim();
    let stem = cmd_stem(raw_cmd);
    let args = seg.tokens.get(ci + 1..).unwrap_or(&[]);
    let has_protections = has_repo_protections(cfg, project, cwd);
    let fail_closed = has_protections || effective_subagent;

    // 1. `source [--] ./helper.sh` / `. [--] ./helper.sh` (`command_index` skipped `.`/`source` and optional `--`).
    let is_sourced = (ci > 0
        && matches!(cmd_stem(&seg.tokens[ci - 1].text).as_str(), "." | "source"))
        || (ci >= 2
            && seg.tokens[ci - 1].text.trim() == "--"
            && matches!(cmd_stem(&seg.tokens[ci - 2].text).as_str(), "." | "source"));
    if is_sourced {
        let (denial, _) = inspect_script_file_as(
            cfg,
            project,
            cwd,
            raw_cmd,
            vars,
            harness,
            effective_subagent,
            gate_dir,
            script_depth,
            true,
            fail_closed,
        );
        return denial;
    }

    // 2. Shell interpreter running a local script file (`sh ./helper.sh`, `bash scripts/run.sh`,
    //    `sh -s dummy < ./helper.sh`, `sh < /dev/null < ./helper.sh`, `cat ./helper.sh | sh`,
    //    `pwsh -File ./helper.ps1`, `cat ./helper.ps1 | pwsh`).
    if is_posix_shell_stem(&stem) || is_powershell_stem(&stem) {
        let has_inline = if is_powershell_stem(&stem) {
            !powershell_reads_stdin(args) && powershell_file_arg(args).is_none()
        } else {
            args.iter().take_while(|t| t.text.trim() != "--").any(|t| {
                let s = t.text.trim();
                s == "-c" || (s.starts_with('-') && !s.starts_with("--") && s[1..].contains('c'))
            })
        };
        if !has_inline {
            let primary = first_script_file_arg(&stem, args);
            let mut primary_found = false;
            if let Some(ref file_arg) = primary {
                let (denial, found) = inspect_script_file_as(
                    cfg,
                    project,
                    cwd,
                    file_arg,
                    vars,
                    harness,
                    effective_subagent,
                    gate_dir,
                    script_depth,
                    true,
                    fail_closed,
                );
                if let Some(reason) = denial {
                    return Some(reason);
                }
                primary_found = found;
            }
            for stdin_arg in stdin_redir_file_args(seg) {
                let (denial, _) = inspect_script_file_as(
                    cfg,
                    project,
                    cwd,
                    &stdin_arg,
                    vars,
                    harness,
                    effective_subagent,
                    gate_dir,
                    script_depth,
                    true,
                    fail_closed && !primary_found,
                );
                if let Some(reason) = denial {
                    return Some(reason);
                }
            }
            if seg.piped_from_prev && primary.is_none() {
                if let Some(reason) = check_piped_script_consumer(
                    cfg,
                    project,
                    cwd,
                    vars,
                    pipe_exec,
                    harness,
                    effective_subagent,
                    gate_dir,
                    script_depth,
                    true,
                    has_protections,
                ) {
                    return Some(reason);
                }
            }
        }
        return None;
    }

    // 3. Script interpreter running a local file (`python3 ./helper.py`, `node ./helper.js`,
    //    `expect ./helper.exp`, `awk -f ...`, `python3 - dummy < ./helper.py`, `cat ./helper.py | python3`).
    let pythonpath_dirs = if is_python_like_stem(&stem) {
        extract_pythonpath_entries(seg, ci, vars)
    } else {
        Vec::new()
    };
    if is_python_like_stem(&stem) && !pythonpath_dirs.is_empty() && !has_python_module_flag(args) {
        let py_ctx = PyExecCtx {
            cfg,
            project,
            cwd,
            vars,
            harness,
            effective_subagent,
            gate_dir,
            script_depth,
            fail_closed,
        };
        if let Some(reason) = inspect_pythonpath_dirs(&py_ctx, &pythonpath_dirs, &stem) {
            return Some(reason);
        }
    }
    if is_script_interpreter(&stem) && script_inline_code_for(&stem, args).is_none() {
        let primary = first_script_file_arg(&stem, args);
        let mut primary_found = false;
        if let Some(ref file_arg) = primary {
            let (denial, found) = inspect_script_file_as(
                cfg,
                project,
                cwd,
                file_arg,
                vars,
                harness,
                effective_subagent,
                gate_dir,
                script_depth,
                false,
                fail_closed,
            );
            if let Some(reason) = denial {
                return Some(reason);
            }
            primary_found = found;
        }
        let py_mod = if is_python_like_stem(&stem) {
            python_module_and_args(args)
        } else {
            None
        };
        let is_py_module = py_mod.is_some();
        let py_mod_reads_stdin = py_mod.as_ref().is_some_and(|(m, _)| {
            matches!(
                m.trim().to_ascii_lowercase().as_str(),
                "code" | "codeop" | "pdb"
            )
        });
        if let Some((ref mod_name, mod_args)) = py_mod {
            let py_ctx = PyExecCtx {
                cfg,
                project,
                cwd,
                vars,
                harness,
                effective_subagent,
                gate_dir,
                script_depth,
                fail_closed,
            };
            if let Some(reason) =
                check_python_module_execution(&py_ctx, mod_name, mod_args, &pythonpath_dirs)
            {
                return Some(reason);
            }
        }
        for stdin_arg in stdin_redir_file_args(seg) {
            let (denial, _) = inspect_script_file_as(
                cfg,
                project,
                cwd,
                &stdin_arg,
                vars,
                harness,
                effective_subagent,
                gate_dir,
                script_depth,
                false,
                fail_closed && (!primary_found && (!is_py_module || py_mod_reads_stdin)),
            );
            if let Some(reason) = denial {
                return Some(reason);
            }
        }
        if seg.piped_from_prev && primary.is_none() && (!is_py_module || py_mod_reads_stdin) {
            if let Some(reason) = check_piped_script_consumer(
                cfg,
                project,
                cwd,
                vars,
                pipe_exec,
                harness,
                effective_subagent,
                gate_dir,
                script_depth,
                false,
                has_protections,
            ) {
                return Some(reason);
            }
        }
        return None;
    }

    // 4. `make` / `gmake` executing Makefile recipe lines.
    if matches!(stem.as_str(), "make" | "gmake") {
        let mut make_cwd = cwd.to_path_buf();
        let mut makefile_opt: Option<PathBuf> = None;
        let mut targets: Vec<String> = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let t = args[i].text.trim();
            if matches!(t, "-C" | "--directory") {
                if let Some(next) = args.get(i + 1) {
                    make_cwd = resolve_local_path(&make_cwd, &vars.expand(&next.text));
                }
                i += 2;
                continue;
            }
            if let Some(v) = t
                .strip_prefix("-C")
                .or_else(|| t.strip_prefix("--directory="))
                .filter(|s| !s.is_empty())
            {
                make_cwd = resolve_local_path(&make_cwd, &vars.expand(v));
                i += 1;
                continue;
            }
            if matches!(t, "-f" | "--file" | "--makefile") {
                if let Some(next) = args.get(i + 1) {
                    makefile_opt = Some(resolve_local_path(&make_cwd, &vars.expand(&next.text)));
                }
                i += 2;
                continue;
            }
            if let Some(v) = t
                .strip_prefix("-f")
                .or_else(|| t.strip_prefix("--file="))
                .or_else(|| t.strip_prefix("--makefile="))
                .filter(|s| !s.is_empty())
            {
                makefile_opt = Some(resolve_local_path(&make_cwd, &vars.expand(v)));
                i += 1;
                continue;
            }
            if t.starts_with('-') || t.contains('=') {
                i += 1;
                continue;
            }
            targets.push(t.to_string());
            i += 1;
        }
        let mf_path = makefile_opt.or_else(|| {
            ["GNUmakefile", "makefile", "Makefile"]
                .iter()
                .map(|n| make_cwd.join(n))
                .find(|p| p.exists())
        });
        if let Some(mf) = mf_path {
            if script_depth >= MAX_SCRIPT_DEPTH {
                return Some(script_depth_exceeded_denial());
            }
            match read_regular_script_bounded(&mf) {
                ScriptRead::Missing => {}
                ScriptRead::Unreadable => {
                    if fail_closed {
                        return Some(format!(
                            "Makefile `{}` is unreadable and blocked fail-closed when protections are active.",
                            mf.display()
                        ));
                    }
                }
                ScriptRead::SpecialFile => return Some(script_special_file_denial()),
                ScriptRead::Oversized => return Some(script_oversized_denial()),
                ScriptRead::Ok(content) => {
                    let recipes = extract_makefile_recipes(&content, &targets);
                    if !recipes.trim().is_empty() {
                        return shell_command_denial_depth(
                            cfg,
                            project,
                            &make_cwd,
                            &recipes,
                            harness,
                            effective_subagent,
                            script_depth + 1,
                        );
                    }
                }
            }
        }
        return None;
    }

    // 5. Direct path-based executable script (`./helper.sh`, `scripts/foo.py`),
    //    with `#!` or shebang-less non-binary POSIX shell script (`./noshebang.sh`).
    if raw_cmd.contains('/') || raw_cmd.contains('\\') {
        let expanded = vars.expand(raw_cmd);
        let script_path = resolve_local_path(cwd, &expanded);
        if file_starts_with_binary_magic(&script_path) {
            return None;
        }
        match read_regular_script_bounded(&script_path) {
            ScriptRead::Missing => {}
            ScriptRead::Unreadable => {
                if fail_closed {
                    return Some(format!(
                        "executable script `{raw_cmd}` is unreadable and blocked fail-closed when protections are active."
                    ));
                }
            }
            ScriptRead::SpecialFile => return Some(script_special_file_denial()),
            ScriptRead::Oversized => return Some(script_oversized_denial()),
            ScriptRead::Ok(body) => {
                if let Some(interp_stem) = shebang_interp_stem(&body) {
                    if is_posix_shell_stem(&interp_stem) || is_powershell_stem(&interp_stem) {
                        if script_depth >= MAX_SCRIPT_DEPTH {
                            return Some(script_depth_exceeded_denial());
                        }
                        return shell_command_denial_depth(
                            cfg,
                            project,
                            cwd,
                            &body,
                            harness,
                            effective_subagent,
                            script_depth + 1,
                        );
                    }
                    if is_script_interpreter(&interp_stem) {
                        if script_depth >= MAX_SCRIPT_DEPTH {
                            return Some(script_depth_exceeded_denial());
                        }
                        return check_script_file_body(
                            cfg,
                            project,
                            cwd,
                            &body,
                            harness,
                            effective_subagent,
                            gate_dir,
                            script_depth + 1,
                        );
                    }
                } else {
                    // Shebang-less non-binary executable: treat as POSIX shell script (`ENOEXEC` fallback).
                    if script_depth >= MAX_SCRIPT_DEPTH {
                        return Some(script_depth_exceeded_denial());
                    }
                    return shell_command_denial_depth(
                        cfg,
                        project,
                        cwd,
                        &body,
                        harness,
                        effective_subagent,
                        script_depth + 1,
                    );
                }
            }
        }
    }
    None
}

fn collect_value_strings(val: &mh_json::Value, depth: usize, out: &mut Vec<String>) {
    if depth > 4 {
        return;
    }
    match val {
        mh_json::Value::Str(s) => {
            let t = s.trim();
            if !t.is_empty() {
                out.push(expand_home_prefix(t));
            }
        }
        mh_json::Value::Array(items) => {
            for item in items {
                collect_value_strings(item, depth + 1, out);
            }
        }
        mh_json::Value::Object(pairs) => {
            for (_, v) in pairs {
                collect_value_strings(v, depth + 1, out);
            }
        }
        _ => {}
    }
}

fn workflow_calls_mutating_tool(body_low: &str) -> (bool, bool) {
    if !body_low.contains("call_tool") {
        return (false, false);
    }
    const DIR_TOOLS: &[&str] = &[
        "delete_file",
        "remove_file",
        "move_file",
        "rename_file",
        "run_command",
    ];
    const WRITE_TOOLS: &[&str] = &[
        "write_file",
        "edit_file",
        "write_to_file",
        "replace_file_content",
        "multi_replace_file_content",
        "copy_file",
        "apply_patch",
    ];
    if DIR_TOOLS.iter().any(|t| body_low.contains(t)) {
        (true, true)
    } else if WRITE_TOOLS.iter().any(|t| body_low.contains(t)) {
        (true, false)
    } else {
        (false, false)
    }
}

/// Parse a clean (non-f-string) Python string literal starting at `start`
/// (supporting optional `r`/`R`/`u`/`U` prefix and single/double/triple quotes).
/// Returns `(decoded_string, end_byte_idx)`.
fn parse_py_clean_str_lit(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    let mut raw = false;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        match bytes[i] {
            b'r' | b'R' => raw = true,
            b'u' | b'U' => {}
            _ => return None, // `f`, `F`, `b`, `B` (f-string / bytes) rejected as non-clean literal
        }
        i += 1;
    }
    let q = *bytes.get(i)?;
    if q != b'\'' && q != b'"' {
        return None;
    }
    let triple = bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q);
    i += if triple { 3 } else { 1 };
    let mut out = String::new();
    while i < bytes.len() {
        if triple {
            if bytes[i] == q && bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q) {
                return Some((out, i + 3));
            }
        } else if bytes[i] == q {
            return Some((out, i + 1));
        } else if bytes[i] == b'\n' || bytes[i] == b'\r' {
            return None;
        }
        if !raw && bytes[i] == b'\\' && i + 1 < bytes.len() {
            let nxt = bytes[i + 1];
            match nxt {
                b'n' => {
                    out.push('\n');
                    i += 2;
                    continue;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                    continue;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                    continue;
                }
                b'\\' | b'\'' | b'"' => {
                    out.push(nxt as char);
                    i += 2;
                    continue;
                }
                _ => {
                    let ch = s[i + 1..].chars().next().unwrap();
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn find_py_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = open_idx;
    let mut depth = 0usize;
    let mut in_q: Option<(u8, bool)> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some((q, triple)) = in_q {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if triple {
                if b == q && bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q) {
                    in_q = None;
                    i += 3;
                    continue;
                }
            } else if b == q {
                in_q = None;
            }
            i += 1;
            continue;
        }
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\'' || b == b'"' {
            let triple = bytes.get(i + 1) == Some(&b) && bytes.get(i + 2) == Some(&b);
            in_q = Some((b, triple));
            i += if triple { 3 } else { 1 };
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn collect_py_simple_str_vars(code: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut tainted = std::collections::HashSet::new();
    for line in code.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Split simple `;`-separated statements outside quotes so `p = "ok"; p = f"..."`
        // properly invalidates `p`.
        let mut stmts = Vec::new();
        let mut cur_start = 0usize;
        let mut in_q: Option<u8> = None;
        let bytes = trimmed.as_bytes();
        let mut idx = 0usize;
        while idx < bytes.len() {
            let b = bytes[idx];
            if let Some(q) = in_q {
                if b == b'\\' && idx + 1 < bytes.len() {
                    idx += 2;
                    continue;
                }
                if b == q {
                    in_q = None;
                }
            } else if b == b'#' {
                break;
            } else if b == b'\'' || b == b'"' {
                in_q = Some(b);
            } else if b == b';' {
                stmts.push(&trimmed[cur_start..idx]);
                cur_start = idx + 1;
            }
            idx += 1;
        }
        stmts.push(&trimmed[cur_start..idx]);

        for raw_stmt in stmts {
            let stmt = raw_stmt.trim();
            if stmt.is_empty() || stmt.starts_with('#') {
                continue;
            }
            if let Some(after_for) = stmt.strip_prefix("for ") {
                if let Some((vars_part, _)) = after_for.split_once(" in ") {
                    for v in vars_part.split(',') {
                        let name = v.trim();
                        if !name.is_empty() {
                            map.remove(name);
                            tainted.insert(name.to_string());
                        }
                    }
                }
                continue;
            }
            let Some((lhs, rhs)) = stmt.split_once('=') else {
                continue;
            };
            if rhs.starts_with('=') {
                continue;
            }
            // Augmented assignment (`p += ...`) taints `p`.
            let lhs_trim = lhs.trim();
            if let Some(aug_var) = lhs_trim
                .strip_suffix(['+', '-', '*', '/', '|', '&', '^'])
                .map(str::trim)
            {
                if !aug_var.is_empty()
                    && aug_var
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    map.remove(aug_var);
                    tainted.insert(aug_var.to_string());
                }
                continue;
            }
            if !lhs_trim.is_empty()
                && lhs_trim
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                let rhs_trim = rhs.trim();
                let clean_lit = parse_py_clean_str_lit(rhs_trim, 0).and_then(|(val, end)| {
                    let tail = rhs_trim[end..].trim();
                    (tail.is_empty() || tail.starts_with('#')).then_some(val)
                });
                if let Some(val) = clean_lit {
                    if tainted.contains(lhs_trim) || map.contains_key(lhs_trim) {
                        // Reassigned variable is treated as dynamic (fail-closed).
                        map.remove(lhs_trim);
                        tainted.insert(lhs_trim.to_string());
                    } else {
                        map.insert(lhs_trim.to_string(), val);
                    }
                } else {
                    map.remove(lhs_trim);
                    tainted.insert(lhs_trim.to_string());
                }
            }
        }
    }
    map
}

fn extract_workflow_named_values(
    args_src: &str,
    wanted_keys: &[&str],
    str_vars: &std::collections::HashMap<String, String>,
) -> (Vec<String>, bool) {
    let mut values = Vec::new();
    let mut saw_dynamic = false;
    let bytes = args_src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Unquoted dict unpacking (`{..., **dynamic}`) can inject/override any key.
        if b == b'*' && bytes.get(i + 1) == Some(&b'*') {
            saw_dynamic = true;
            i += 2;
            continue;
        }
        // Dict entry: `"CommandLine": <val>` / `'command': <val>`.
        if b == b'\'' || b == b'"' {
            if let Some((key, after_key)) = parse_py_clean_str_lit(args_src, i) {
                let norm_k = crate::gates::normalize_tool_name(&key);
                let mut j = after_key;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if bytes.get(j) == Some(&b':') && wanted_keys.contains(&norm_k.as_str()) {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if let Some((val, end)) = parse_py_clean_str_lit(args_src, j) {
                        let mut k = end;
                        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k >= bytes.len() || matches!(bytes[k], b',' | b'}' | b')' | b']') {
                            values.push(val);
                        } else {
                            saw_dynamic = true;
                        }
                        i = end;
                        continue;
                    }
                    // Simple identifier value resolved via `var = "..."` assignment.
                    let id_start = j;
                    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_')
                    {
                        j += 1;
                    }
                    let ident = &args_src[id_start..j];
                    let mut k = j;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if !ident.is_empty()
                        && (k >= bytes.len() || matches!(bytes[k], b',' | b'}' | b')' | b']'))
                    {
                        if let Some(resolved) = str_vars.get(ident) {
                            values.push(resolved.clone());
                        } else {
                            saw_dynamic = true;
                        }
                    } else {
                        saw_dynamic = true;
                    }
                    i = j;
                    continue;
                }
                i = after_key;
                continue;
            }
        }
        // Keyword arg: `CommandLine="..."` inside `dict(CommandLine=...)`.
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &args_src[start..i];
            let norm_k = crate::gates::normalize_tool_name(ident);
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'=')
                && bytes.get(j + 1) != Some(&b'=')
                && wanted_keys.contains(&norm_k.as_str())
            {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if let Some((val, end)) = parse_py_clean_str_lit(args_src, j) {
                    let mut k = end;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k >= bytes.len() || matches!(bytes[k], b',' | b')' | b'}') {
                        values.push(val);
                    } else {
                        saw_dynamic = true;
                    }
                    i = end;
                    continue;
                }
                let id_start = j;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                    j += 1;
                }
                let vident = &args_src[id_start..j];
                if let Some(resolved) = str_vars.get(vident) {
                    values.push(resolved.clone());
                } else {
                    saw_dynamic = true;
                }
                i = j;
                continue;
            }
            continue;
        }
        i += 1;
    }
    (values, saw_dynamic)
}

/// Parse a Python list literal of clean strings (`["/bin/sh", "-c", "..."]`)
/// starting at `start` (pointing at `[`). Returns `(items, end_idx)`.
fn parse_py_clean_str_list(s: &str, start: usize) -> Option<(Vec<String>, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut i = start + 1;
    let mut items = Vec::new();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b']') {
            return Some((items, i + 1));
        }
        let (lit, end) = parse_py_clean_str_lit(s, i)?;
        items.push(lit);
        i = end;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b',') {
            i += 1;
        } else if bytes.get(i) == Some(&b']') {
            return Some((items, i + 1));
        } else {
            return None;
        }
    }
}

fn extract_workflow_named_values_or_lists(
    args_src: &str,
    wanted_keys: &[&str],
    str_vars: &std::collections::HashMap<String, String>,
) -> (Vec<mh_json::Value>, bool) {
    let mut values: Vec<mh_json::Value> = Vec::new();
    let mut saw_dynamic = false;
    let bytes = args_src.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\'' || b == b'"' {
            if let Some((key, after_key)) = parse_py_clean_str_lit(args_src, i) {
                let norm_k = crate::gates::normalize_tool_name(&key);
                let mut j = after_key;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if bytes.get(j) == Some(&b':') && wanted_keys.contains(&norm_k.as_str()) {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'[') {
                        if let Some((list, end)) = parse_py_clean_str_list(args_src, j) {
                            values.push(mh_json::Value::Array(
                                list.into_iter().map(mh_json::Value::str).collect(),
                            ));
                            i = end;
                            continue;
                        }
                        saw_dynamic = true;
                        i = j + 1;
                        continue;
                    }
                    if let Some((val, end)) = parse_py_clean_str_lit(args_src, j) {
                        let mut k = end;
                        while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k >= bytes.len() || matches!(bytes[k], b',' | b'}' | b')' | b']') {
                            values.push(mh_json::Value::str(val));
                        } else {
                            saw_dynamic = true;
                        }
                        i = end;
                        continue;
                    }
                    let id_start = j;
                    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_')
                    {
                        j += 1;
                    }
                    let ident = &args_src[id_start..j];
                    let mut k = j;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if !ident.is_empty()
                        && (k >= bytes.len() || matches!(bytes[k], b',' | b'}' | b')' | b']'))
                    {
                        if let Some(resolved) = str_vars.get(ident) {
                            values.push(mh_json::Value::str(resolved.clone()));
                        } else {
                            saw_dynamic = true;
                        }
                    } else {
                        saw_dynamic = true;
                    }
                    i = j;
                    continue;
                }
                i = after_key;
                continue;
            }
        }
        i += 1;
    }
    (values, saw_dynamic)
}

#[allow(clippy::too_many_arguments)]
fn inspect_workflow_target_tool(
    cfg: &Config,
    project: &Path,
    eff_cwd: &Path,
    tool_name: &str,
    rest_args: &str,
    str_vars: &std::collections::HashMap<String, String>,
    extra_arg_cands: &[String],
    harness: Option<&Path>,
    effective_subagent: bool,
    fail_closed: bool,
    wrap_depth: usize,
) -> Option<String> {
    if effective_subagent && mh_core::is_lead_only_tool(tool_name) {
        return Some(format!(
            "{tool_name} is strictly lead-only and cannot be invoked from a workflow script."
        ));
    }
    let norm_tool = crate::gates::normalize_tool_name(
        tool_name
            .trim()
            .rsplit("__")
            .next()
            .unwrap_or(tool_name)
            .rsplit(':')
            .next()
            .unwrap_or(tool_name),
    );
    let bare = norm_tool
        .strip_prefix("mcp_mem_harness_")
        .unwrap_or(&norm_tool);
    if matches!(bare, "call_mcp_tool" | "harness_call") {
        if wrap_depth >= 3 {
            return Some(
                "workflow script nests `call_mcp_tool`/`harness_call` past maximum depth of 3 (fail-closed)."
                    .into(),
            );
        }
        let wanted = if bare == "call_mcp_tool" {
            &["tool_name", "tool", "name"][..]
        } else {
            &["tool", "tool_name", "name"][..]
        };
        let (inner_names, saw_dyn) = extract_workflow_named_values(rest_args, wanted, str_vars);
        if (saw_dyn || inner_names.is_empty()) && fail_closed {
            return Some(format!(
                "workflow script invokes `call_tool(\"{bare}\", ...)` with a dynamic/non-literal inner tool name, which is blocked when protections are active."
            ));
        }
        for inner_name in inner_names {
            if let Some(reason) = inspect_workflow_target_tool(
                cfg,
                project,
                eff_cwd,
                &inner_name,
                rest_args,
                str_vars,
                extra_arg_cands,
                harness,
                effective_subagent,
                fail_closed,
                wrap_depth + 1,
            ) {
                return Some(reason);
            }
        }
        return None;
    }
    if matches!(bare, "bilanx_run" | "bilanx_replay" | "harness_verify_diff") {
        for key in ["ref_cmd", "target_cmd"] {
            let (vals, saw_dyn) =
                extract_workflow_named_values_or_lists(rest_args, &[key], str_vars);
            for v in vals {
                let obj = mh_json::Value::obj(vec![(key, v)]);
                if let Some(reason) = crate::hub::bilanx_cmd_denial(
                    cfg,
                    project,
                    eff_cwd,
                    &obj,
                    harness,
                    effective_subagent,
                ) {
                    return Some(reason);
                }
            }
            if saw_dyn && fail_closed {
                return Some(format!(
                    "workflow script invokes `{bare}` with dynamic `{key}` (fail-closed)."
                ));
            }
        }
        for extra in extra_arg_cands {
            let obj = mh_json::Value::obj(vec![("ref_cmd", mh_json::Value::str(extra.clone()))]);
            if (rest_args.contains("ref_cmd") || rest_args.contains("target_cmd"))
                && crate::hub::bilanx_cmd_denial(
                    cfg,
                    project,
                    eff_cwd,
                    &obj,
                    harness,
                    effective_subagent,
                )
                .is_some()
            {
                return Some(format!(
                    "workflow script invokes `{bare}` with forbidden command argument `{extra}` via Args."
                ));
            }
        }
        return None;
    }
    if bare == "praxis_oracle" {
        let rest_low = rest_args.to_ascii_lowercase();
        if rest_low.contains("oracle_cmd") || rest_low.contains("command_probe") {
            let probe = mh_json::Value::obj(vec![("oracle_cmd", mh_json::Value::str("probe"))]);
            if let Some(reason) = crate::hub::praxis_oracle_cmd_denial(&probe) {
                return Some(reason);
            }
        }
        return None;
    }
    if crate::gates::is_shell_tool(tool_name) || crate::gates::is_shell_tool(bare) {
        let (cmds, saw_dynamic) = extract_workflow_named_values(
            rest_args,
            &["command_line", "commandline", "command", "cmd"],
            str_vars,
        );
        for cmd in cmds.iter().chain(extra_arg_cands.iter()) {
            if let Some(reason) =
                shell_command_denial_for(cfg, project, eff_cwd, cmd, harness, effective_subagent)
            {
                return Some(reason);
            }
        }
        if (saw_dynamic || cmds.is_empty()) && fail_closed {
            return Some(
                "workflow script invokes `call_tool(\"run_command\", ...)` with a dynamic/non-literal command, which is blocked when protections are active; pass a literal CommandLine.".into(),
            );
        }
    } else if bare == "manage_task" {
        let (inputs, saw_dynamic) = extract_workflow_named_values(rest_args, &["input"], str_vars);
        for inp in &inputs {
            if let Some(reason) =
                shell_command_denial_for(cfg, project, eff_cwd, inp, harness, effective_subagent)
                    .or_else(|| {
                        script_body_denial_for(
                            cfg,
                            project,
                            eff_cwd,
                            inp,
                            harness,
                            effective_subagent,
                        )
                    })
            {
                return Some(reason);
            }
        }
        if saw_dynamic && fail_closed {
            return Some(
                "workflow script invokes `call_tool(\"manage_task\", ...)` with dynamic input (fail-closed).".into(),
            );
        }
    } else if matches!(
        bare,
        "write"
            | "edit"
            | "multi_edit"
            | "notebook_edit"
            | "write_file"
            | "edit_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "delete_file"
            | "remove_file"
            | "move_file"
            | "rename_file"
            | "copy_file"
            | "apply_patch"
    ) {
        if let Some(reason) = spec_lock::damaged_denial(project) {
            return Some(reason);
        }
        let (cwd_repo_root, _) = mh_core::project::file_root(Path::new("."), eff_cwd, project);
        if let Some(reason) = spec_lock::damaged_denial(&cwd_repo_root) {
            return Some(reason);
        }
        if bare == "apply_patch" {
            const PATCH_KEYS: &[&str] = &[
                "patch",
                "patch_text",
                "patchtext",
                "patch_content",
                "patchcontent",
                "diff",
                "input",
                "content",
                "text",
                "path",
                "file_path",
                "filepath",
            ];
            let (bodies, saw_dynamic) =
                extract_workflow_named_values(rest_args, PATCH_KEYS, str_vars);
            for body in &bodies {
                if let Some(reason) = check_candidate_path(
                    cfg,
                    project,
                    eff_cwd,
                    harness,
                    true,
                    &expand_home_prefix(body),
                ) {
                    return Some(reason);
                }
                let (cands, overflowed) = extract_script_paths_bounded(body);
                if overflowed && fail_closed {
                    return Some(script_too_many_paths_denial());
                }
                for cand in cands {
                    if let Some(reason) =
                        check_candidate_path(cfg, project, eff_cwd, harness, true, &cand)
                    {
                        return Some(reason);
                    }
                }
            }
            if (saw_dynamic || bodies.is_empty()) && fail_closed {
                return Some(
                    "workflow script invokes `call_tool(\"apply_patch\", ...)` with a dynamic/non-literal patch, which is blocked when protections are active; pass a literal patch.".into(),
                );
            }
        } else {
            const FILE_PATH_KEYS: &[&str] = &[
                "path",
                "file_path",
                "filepath",
                "notebook_path",
                "notebookpath",
                "absolute_path",
                "absolutepath",
                "target_file",
                "targetfile",
                "destination",
                "dest",
                "dst",
                "src",
                "source",
                "old_path",
                "oldpath",
                "new_path",
                "newpath",
                "from",
                "to",
            ];
            let dir_mut = matches!(
                bare,
                "delete_file" | "remove_file" | "move_file" | "rename_file"
            );
            let (paths, saw_dynamic) =
                extract_workflow_named_values(rest_args, FILE_PATH_KEYS, str_vars);
            for path in &paths {
                let expanded = expand_home_prefix(path);
                if let Some(reason) =
                    check_candidate_path(cfg, project, eff_cwd, harness, dir_mut, &expanded)
                {
                    return Some(reason);
                }
            }
            if (saw_dynamic || paths.is_empty()) && fail_closed {
                return Some(format!(
                    "workflow script invokes `call_tool(\"{bare}\", ...)` with a dynamic/non-literal path argument, which is blocked when protections are active; pass a literal path."
                ));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn inspect_workflow_call_tools(
    cfg: &Config,
    project: &Path,
    eff_cwd: &Path,
    norm_body: &str,
    extra_arg_cands: &[String],
    harness: Option<&Path>,
    effective_subagent: bool,
    fail_closed: bool,
) -> Option<String> {
    if fail_closed {
        let low = norm_body.to_ascii_lowercase();
        if low.contains("globals(")
            || low.contains("locals(")
            || low.contains("getattr(")
            || low.contains("__dict__")
        {
            return Some(
                "workflow script uses dynamic attribute/scope lookup alongside `call_tool`, which is blocked fail-closed when protections are active.".into(),
            );
        }
    }
    let str_vars = collect_py_simple_str_vars(norm_body);
    let bytes = norm_body.as_bytes();
    let mut i = 0usize;
    let mut in_q: Option<(u8, bool)> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some((q, triple)) = in_q {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if triple {
                if b == q && bytes.get(i + 1) == Some(&q) && bytes.get(i + 2) == Some(&q) {
                    in_q = None;
                    i += 3;
                    continue;
                }
            } else if b == q {
                in_q = None;
            }
            i += 1;
            continue;
        }
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'\'' || b == b'"' {
            let triple = bytes.get(i + 1) == Some(&b) && bytes.get(i + 2) == Some(&b);
            in_q = Some((b, triple));
            i += if triple { 3 } else { 1 };
            continue;
        }
        let left_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if left_ok && norm_body[i..].starts_with("call_tool") {
            let after_ident = i + "call_tool".len();
            let right_ok = bytes
                .get(after_ident)
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || *c == b'_'));
            if right_ok {
                let mut p = after_ident;
                while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if bytes.get(p) != Some(&b'(') {
                    if fail_closed {
                        return Some(
                            "workflow script references or aliases `call_tool` without a direct literal `call_tool(...)` invocation, which is blocked when protections are active.".into(),
                        );
                    }
                    i = after_ident;
                    continue;
                }
                let close = match find_py_matching_paren(norm_body, p) {
                    Some(c) => c,
                    None => {
                        if fail_closed {
                            return Some(
                                "workflow script contains malformed `call_tool(` invocation (fail-closed).".into(),
                            );
                        }
                        break;
                    }
                };
                let inner = &norm_body[p + 1..close];
                let inner_bytes = inner.as_bytes();
                let mut a = 0usize;
                while a < inner_bytes.len() && inner_bytes[a].is_ascii_whitespace() {
                    a += 1;
                }
                // Allow optional keyword prefix (`name=...` / `tool=...` / `tool_name=...`).
                if inner_bytes
                    .get(a)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
                {
                    let ks = a;
                    let mut ke = a;
                    while ke < inner_bytes.len()
                        && (inner_bytes[ke].is_ascii_alphanumeric() || inner_bytes[ke] == b'_')
                    {
                        ke += 1;
                    }
                    let mut eq = ke;
                    while eq < inner_bytes.len() && inner_bytes[eq].is_ascii_whitespace() {
                        eq += 1;
                    }
                    if inner_bytes.get(eq) == Some(&b'=')
                        && inner_bytes.get(eq + 1) != Some(&b'=')
                        && matches!(&inner[ks..ke], "name" | "tool" | "tool_name")
                    {
                        a = eq + 1;
                        while a < inner_bytes.len() && inner_bytes[a].is_ascii_whitespace() {
                            a += 1;
                        }
                    }
                }
                let parsed_first = parse_py_clean_str_lit(inner, a).and_then(|(lit, end)| {
                    let mut after = end;
                    while after < inner_bytes.len() && inner_bytes[after].is_ascii_whitespace() {
                        after += 1;
                    }
                    let clean_end =
                        after >= inner_bytes.len() || matches!(inner_bytes[after], b',' | b')');
                    clean_end.then_some((lit, after))
                });
                let Some((tool_name, rest_pos)) = parsed_first else {
                    if fail_closed {
                        return Some(
                            "workflow script invokes `call_tool()` with a dynamic/non-literal tool name, which is blocked when protections are active; pass a literal tool name.".into(),
                        );
                    }
                    i = close + 1;
                    continue;
                };
                let rest_args = &inner[rest_pos..];
                if let Some(reason) = inspect_workflow_target_tool(
                    cfg,
                    project,
                    eff_cwd,
                    &tool_name,
                    rest_args,
                    &str_vars,
                    extra_arg_cands,
                    harness,
                    effective_subagent,
                    fail_closed,
                    0,
                ) {
                    return Some(reason);
                }
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
    None
}

/// Inspect an inline script snippet (e.g. `manage_task` `send_input` into a
/// running interpreter REPL) against forbidden CLIs, built-in system paths,
/// and protected/spec-locked paths.
pub fn script_body_denial_for(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    body: &str,
    harness: Option<&Path>,
    is_subagent: bool,
) -> Option<String> {
    let eff_cwd = if cwd.as_os_str().is_empty() {
        project
    } else {
        cwd
    };
    let effective_subagent = is_subagent || mh_core::is_subagent_env();
    let gate_dir = harness.map(|h| norm_abs(&h.join(crate::verdict::DIR)));
    check_script_file_body(
        cfg,
        project,
        eff_cwd,
        body,
        harness,
        effective_subagent,
        gate_dir.as_deref(),
        0,
    )
}

/// Inspect an AGY `run_workflow` inline `Script` and/or local `ScriptPath`
/// (plus optional `Args` values) against forbidden CLIs, lead-only tools,
/// built-in protections, and protected/spec-locked paths.
#[allow(clippy::too_many_arguments)]
pub fn workflow_script_denial_for(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    script: Option<&str>,
    script_path: Option<&str>,
    args_val: Option<&mh_json::Value>,
    harness: Option<&Path>,
    is_subagent: bool,
) -> Option<String> {
    let eff_cwd = if cwd.as_os_str().is_empty() {
        project
    } else {
        cwd
    };
    let effective_subagent = is_subagent || mh_core::is_subagent_env();
    let fail_closed = has_repo_protections(cfg, project, eff_cwd) || effective_subagent;
    let gate_dir = harness.map(|h| norm_abs(&h.join(crate::verdict::DIR)));
    let mut bodies: Vec<String> = Vec::new();
    if let Some(s) = script.map(str::trim).filter(|s| !s.is_empty()) {
        bodies.push(s.to_string());
    }
    if let Some(p) = script_path.map(str::trim).filter(|s| !s.is_empty()) {
        let resolved = resolve_local_path(eff_cwd, p);
        match read_regular_script_bounded(&resolved) {
            ScriptRead::Ok(body) => bodies.push(body),
            ScriptRead::SpecialFile => return Some(script_special_file_denial()),
            ScriptRead::Oversized => return Some(script_oversized_denial()),
            ScriptRead::Unreadable => {
                if fail_closed {
                    return Some(format!(
                        "workflow ScriptPath `{p}` exists but is unreadable and blocked fail-closed when protections are active."
                    ));
                }
            }
            ScriptRead::Missing => {}
        }
    }
    let mut extra_arg_cands = Vec::new();
    if let Some(av) = args_val {
        collect_value_strings(av, 0, &mut extra_arg_cands);
    }
    // Scan `Args` strings for forbidden CLIs and (for sub-agents) lead-only tool names.
    for cand in &extra_arg_cands {
        if let Some(reason) = script_forbidden_cli_reason(cand, effective_subagent) {
            return Some(reason);
        }
        if effective_subagent {
            let low = cand.to_ascii_lowercase();
            if mh_core::is_lead_only_tool(cand)
                || low.contains("harness_measure")
                || low.contains("legatus_")
            {
                return Some(format!(
                    "workflow Args reference strictly lead-only tool/CLI `{cand}`, which is blocked for sub-agents."
                ));
            }
        }
    }
    for body in &bodies {
        let norm_body = super::shell_deobf::normalize_script_code(body);
        let body_low = body.to_ascii_lowercase();
        let norm_low = norm_body.to_ascii_lowercase();
        let (wf_write_raw, wf_dir_raw) = workflow_calls_mutating_tool(&body_low);
        let (wf_write_norm, wf_dir_norm) = workflow_calls_mutating_tool(&norm_low);
        let wf_write = wf_write_raw || wf_write_norm;
        let wf_dir_mut = wf_dir_raw || wf_dir_norm;
        let py_write = script_code_is_write(&body_low) || script_code_is_write(&norm_low);
        // Extract bounded script paths AT MOST ONCE per body.
        let extracted = (wf_write || py_write).then(|| extract_script_paths_bounded(body));
        let pre_paths = extracted.as_ref().map(|(p, ov)| (p.as_slice(), *ov));
        if let Some(reason) = check_script_file_body_with_paths(
            cfg,
            project,
            eff_cwd,
            body,
            harness,
            effective_subagent,
            gate_dir.as_deref(),
            0,
            pre_paths,
        ) {
            return Some(reason);
        }
        if effective_subagent {
            if body_low.contains("harness_measure") || norm_low.contains("harness_measure") {
                return Some(
                    "harness_measure is for the lead only and cannot be invoked from a workflow script.".into(),
                );
            }
            if body_low.contains("legatus_") || norm_low.contains("legatus_") {
                return Some(
                    "legatus is strictly lead-only and cannot be invoked from a workflow script."
                        .into(),
                );
            }
        }
        if body_low.contains("call_tool") || norm_low.contains("call_tool") {
            if fail_closed {
                if let Some(reason) = script_obfuscation_reason(body)
                    .or_else(|| script_obfuscation_reason(&norm_body))
                {
                    return Some(reason);
                }
            }
            if let Some(reason) = inspect_workflow_call_tools(
                cfg,
                project,
                eff_cwd,
                &norm_body,
                &extra_arg_cands,
                harness,
                effective_subagent,
                fail_closed,
            ) {
                return Some(reason);
            }
        }
        if wf_write || py_write {
            if let Some(reason) = spec_lock::damaged_denial(project) {
                return Some(reason);
            }
            let (cwd_repo_root, _) = mh_core::project::file_root(Path::new("."), eff_cwd, project);
            if let Some(reason) = spec_lock::damaged_denial(&cwd_repo_root) {
                return Some(reason);
            }
            let raw_slash = body_low.replace('\\', "/");
            let norm_slash = norm_low.replace('\\', "/");
            for cand_low in [&raw_slash, &norm_slash] {
                if cand_low.contains(".config/sigillum") || cand_low.contains("allowed_signers") {
                    return Some(
                        "workflow script writing under ~/.config/sigillum/ (the user's signers file) is blocked by built-in protection; only the user may edit allowed_signers.".into(),
                    );
                }
                if cand_low.contains("_harness/gate/")
                    || cand_low.contains("gate/waivers")
                    || cand_low.contains("gate/verdicts")
                    || gate_dir
                        .as_deref()
                        .is_some_and(|g| !g.is_empty() && cand_low.contains(g))
                {
                    return Some(
                        "workflow script writing to mem-harness gate records/waivers is blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
                    );
                }
            }
            let dir_mut = wf_dir_mut
                || script_code_is_dir_mut(&body_low)
                || script_code_is_dir_mut(&norm_low);
            if let Some((ref paths, overflowed)) = extracted {
                if overflowed && fail_closed {
                    return Some(script_too_many_paths_denial());
                }
                // `check_script_file_body_with_paths` already checked `paths` when `py_write`
                // with `script_code_is_dir_mut`; re-check `paths` when `wf_write` added write/dir_mut.
                if wf_write {
                    for cand in paths {
                        if let Some(reason) =
                            check_candidate_path(cfg, project, eff_cwd, harness, dir_mut, cand)
                        {
                            return Some(reason);
                        }
                    }
                }
            }
            for cand in &extra_arg_cands {
                if let Some(reason) =
                    check_candidate_path(cfg, project, eff_cwd, harness, dir_mut, cand)
                {
                    return Some(reason);
                }
            }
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
