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
use super::shell_expand::{command_index, expand_segments};
use super::shell_guards::{
    self as guards, check_bulk_protection, check_candidate_path, dir_change, git_effective_cwd,
    repo_is_legatus, robocopy_extra_paths, token_path_value, DirChange,
};
use super::shell_lex::{cmd_stem, expand_home_prefix, unescape_subcmd_token, Segment, Tok};
use super::shell_ps::{extract_ps_encoded, PsEncoded};
use super::shell_script::{
    extract_script_paths, is_script_interpreter, script_code_is_dir_mut, script_code_is_write,
    script_inline_code_for,
};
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
    let mut vars = VarTable::default();
    let mut pipe_cands: Vec<String> = Vec::new();
    let mut pipe_is_dir_listing = false;
    let mut pipe_obfuscated = false;
    let mut saw_dangerous_git_env: Option<String> = None;
    let gate_dir = harness.map(|h| norm_abs(&h.join(crate::verdict::DIR)));

    for raw_seg in &segs {
        if !raw_seg.piped_from_prev {
            pipe_cands.clear();
            pipe_is_dir_listing = false;
            pipe_obfuscated = false;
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
        // Inspect two-step local script/Makefile execution (`sh ./helper.sh`,
        // `python3 ./helper.py`, `./helper.sh`, `source ./helper.sh`, `make`)
        // before skipping non-write segments.
        if script_depth < 1 {
            if let Some(reason) = check_local_script_execution(
                cfg,
                project,
                &effective_cwd,
                seg,
                harness,
                effective_subagent,
                gate_dir.as_deref(),
                script_depth,
            ) {
                return Some(reason);
            }
        }
        // Fail closed on obfuscating pipeline filters (`rev`, alphabetic `tr`)
        // piped into `xargs` or a mutator/shell segment.
        if seg.piped_from_prev && pipe_obfuscated {
            let is_xargs_or_exec = command_index(seg).is_some_and(|ci| {
                let st = cmd_stem(&seg.tokens[ci].text);
                st == "xargs"
                    || matches!(st.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh")
                    || is_script_interpreter(&st)
            });
            if segment_is_write(seg) || is_xargs_or_exec {
                return Some(
                    "obfuscated pipeline transform (`rev`/`tr`) piped into mutating/exec stage is blocked by built-in protection; pass plain readable paths.".into(),
                );
            }
        }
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
        if matches!(stem.as_str(), "sed" | "gsed") {
            cands.extend(sed_write_targets(args));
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

fn read_regular_script_bounded(path: &Path) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(path).ok()?;
    let target = if meta.file_type().is_symlink() {
        let canon = std::fs::canonicalize(path).ok()?;
        let cm = std::fs::symlink_metadata(&canon).ok()?;
        if !cm.file_type().is_file() {
            return None;
        }
        canon
    } else if meta.file_type().is_file() {
        path.to_path_buf()
    } else {
        return None;
    };
    let file = std::fs::File::open(target).ok()?;
    let mut buf = Vec::new();
    file.take(128 * 1024).read_to_end(&mut buf).ok()?;
    String::from_utf8(buf).ok()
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

fn first_script_file_arg(stem: &str, args: &[Tok]) -> Option<String> {
    if matches!(stem, "awk" | "gawk" | "mawk" | "nawk") {
        let mut i = 0;
        while i < args.len() {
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
    let mut i = 0;
    while i < args.len() {
        let t = args[i].text.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }
        if t == "--" {
            return args.get(i + 1).map(|n| n.text.trim().to_string());
        }
        if matches!(
            t,
            "-m" | "-W" | "-X" | "-I" | "-r" | "-C" | "-o" | "-e" | "-c" | "-E" | "--eval"
        ) {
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

fn check_script_file_body(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    body: &str,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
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
    let norm_low = body_low.replace('\\', "/");
    if norm_low.contains(".config/sigillum") || norm_low.contains("allowed_signers") {
        return Some(
            "script writing under ~/.config/sigillum/ (the user's signers file) is blocked by built-in protection; only the user may edit allowed_signers.".into(),
        );
    }
    if norm_low.contains("_harness/gate/")
        || norm_low.contains("gate/waivers")
        || norm_low.contains("gate/verdicts")
        || gate_dir.is_some_and(|g| !g.is_empty() && norm_low.contains(g))
    {
        return Some(
            "script writing to mem-harness gate records/waivers is blocked; waivers may only be created by a person running `mem-harness gate waive` in a terminal.".into(),
        );
    }
    let has_protections = !cfg.brief.protected.is_empty()
        || project.join(spec_lock::SPEC_LOCK_MANIFEST).exists()
        || cwd_repo_root.join(spec_lock::SPEC_LOCK_MANIFEST).exists();
    if has_protections {
        if let Some(reason) = script_obfuscation_reason(body) {
            return Some(reason);
        }
    }
    let dir_mut = script_code_is_dir_mut(&body_low);
    for cand in extract_script_paths(body) {
        if let Some(reason) = check_candidate_path(cfg, project, cwd, harness, dir_mut, &cand) {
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
fn check_local_script_execution(
    cfg: &Config,
    project: &Path,
    cwd: &Path,
    seg: &Segment,
    harness: Option<&Path>,
    effective_subagent: bool,
    gate_dir: Option<&str>,
    script_depth: usize,
) -> Option<String> {
    let ci = command_index(seg)?;
    let raw_cmd = seg.tokens[ci].text.trim();
    let stem = cmd_stem(raw_cmd);
    let args = seg.tokens.get(ci + 1..).unwrap_or(&[]);

    // 1. `source ./helper.sh` / `. ./helper.sh` (`command_index` skipped `.`/`source`).
    if ci > 0 && matches!(cmd_stem(&seg.tokens[ci - 1].text).as_str(), "." | "source") {
        let script_path = resolve_local_path(cwd, raw_cmd);
        if let Some(body) = read_regular_script_bounded(&script_path) {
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
        return None;
    }

    // 2. Shell interpreter running a local script file (`sh ./helper.sh`, `bash scripts/run.sh`).
    if matches!(stem.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh") {
        let has_inline = args.iter().any(|t| {
            let s = t.text.trim();
            s == "-c" || (s.starts_with('-') && !s.starts_with("--") && s[1..].contains('c'))
        });
        if !has_inline {
            if let Some(file_arg) = first_script_file_arg(&stem, args) {
                let script_path = resolve_local_path(cwd, &file_arg);
                if let Some(body) = read_regular_script_bounded(&script_path) {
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
        return None;
    }

    // 3. Script interpreter running a local file (`python3 ./helper.py`, `node ./helper.js`, `awk -f ...`).
    if is_script_interpreter(&stem) && script_inline_code_for(&stem, args).is_none() {
        if let Some(file_arg) = first_script_file_arg(&stem, args) {
            let script_path = resolve_local_path(cwd, &file_arg);
            if let Some(body) = read_regular_script_bounded(&script_path) {
                return check_script_file_body(
                    cfg,
                    project,
                    cwd,
                    &body,
                    harness,
                    effective_subagent,
                    gate_dir,
                );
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
                    make_cwd = resolve_local_path(&make_cwd, &next.text);
                }
                i += 2;
                continue;
            }
            if let Some(v) = t
                .strip_prefix("-C")
                .or_else(|| t.strip_prefix("--directory="))
                .filter(|s| !s.is_empty())
            {
                make_cwd = resolve_local_path(&make_cwd, v);
                i += 1;
                continue;
            }
            if matches!(t, "-f" | "--file" | "--makefile") {
                if let Some(next) = args.get(i + 1) {
                    makefile_opt = Some(resolve_local_path(&make_cwd, &next.text));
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
                makefile_opt = Some(resolve_local_path(&make_cwd, v));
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
            if let Some(content) = read_regular_script_bounded(&mf) {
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
        return None;
    }

    // 5. Direct path-based executable script (`./helper.sh`, `scripts/foo.py`) with `#!`.
    if raw_cmd.contains('/') || raw_cmd.contains('\\') {
        let script_path = resolve_local_path(cwd, raw_cmd);
        if let Some(body) = read_regular_script_bounded(&script_path) {
            if let Some(shebang_line) = body.strip_prefix("#!").and_then(|s| s.lines().next()) {
                let mut parts = shebang_line.split_whitespace();
                let interp_raw = parts.next().unwrap_or("");
                let interp_tok = if cmd_stem(interp_raw) == "env" {
                    parts
                        .find(|p| !p.starts_with('-') && !p.contains('='))
                        .unwrap_or("")
                } else {
                    interp_raw
                };
                let interp_stem = cmd_stem(interp_tok);
                if matches!(interp_stem.as_str(), "sh" | "bash" | "zsh" | "dash" | "ksh") {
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
                    return check_script_file_body(
                        cfg,
                        project,
                        cwd,
                        &body,
                        harness,
                        effective_subagent,
                        gate_dir,
                    );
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
