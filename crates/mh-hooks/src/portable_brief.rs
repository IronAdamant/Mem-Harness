//! Compact `<800`-token AGY `PostCompact` repo brief and `<1,000`-token
//! vendor-agnostic portable Markdown brief (`mem-harness brief --repo <path> --markdown`).

use crate::brief::{compose_brief_extras, Extras, Runner};
use mh_core::Config;
use std::path::Path;
use std::time::Duration;

/// `<800`-token budget for AGY `PostCompact` automatic brief injection (~4 chars/token).
pub const POST_COMPACT_MAX_CHARS: usize = 3000;

/// `<1,000`-token budget for portable vendor-agnostic Markdown export (~4 chars/token).
pub const PORTABLE_MARKDOWN_MAX_CHARS: usize = 3800;

/// Build the compact `<800`-token repo-scoped brief injected automatically by
/// AGY `PostCompact`, including saved readiness, active rules, unverified claims,
/// active notes/lessons, presence-gated Mnema recall-sync, and open blockers.
pub fn build_post_compact_brief(
    cfg: &Config,
    project: &Path,
    agent: &str,
    harness: Option<&Path>,
    run: &Runner<'_>,
) -> String {
    let saved = harness.and_then(|h| crate::start::load_ready_aged(h, crate::start::READY_MAX_AGE));
    let f = || saved.clone().map(|(l, _)| l).unwrap_or_default();
    let mut setup_extra = Vec::new();
    let sl = crate::protect::spec_lock::summary(project);
    if sl.damaged {
        let raw_err = sl
            .error
            .as_deref()
            .unwrap_or("corrupt `.sigillum/spec-lock.manifest`");
        let safe_err = mh_core::text::shown(
            &mh_core::text::neutralize_untrusted_inline(raw_err),
            300,
            "harness_status",
        );
        setup_extra.push(format!("- Spec-Lock ERROR (damaged): {safe_err}"));
    } else if sl.configured {
        setup_extra.push(format!(
            "- Spec-Lock active: {} locked path(s) in `.sigillum/spec-lock.manifest`.",
            sl.locked_count
        ));
    }
    let setup_fn = || setup_extra.clone();
    let extras = Extras {
        ready: saved.as_ref().map(|_| &f as &crate::brief::ReadyFn),
        ready_age: saved.as_ref().map(|(_, age)| *age),
        setup: (!setup_extra.is_empty()).then_some(&setup_fn as &crate::brief::SetupFn),
        max_chars: Some(POST_COMPACT_MAX_CHARS.saturating_sub(200)),
        ..Extras::default()
    };
    let mut brief = compose_brief_extras(cfg, project, agent, run, &extras);
    if brief.trim().is_empty() {
        brief = format!(
            "# Mem-Harness brief for {agent}\n\n- Repository: `{}` (no saved rules, open claims, or notes yet).",
            project.display()
        );
    }
    let room = POST_COMPACT_MAX_CHARS.saturating_sub(brief.len().saturating_add(2));
    if room > 200 {
        let env_run = |p: &str, a: &[&str], cwd: &Path, t: Duration, _: &[(String, String)]| {
            run(p, a, cwd, t)
        };
        let recall = crate::recall_sync::run_recall_sync_dedup(
            cfg,
            project,
            "post compact active rules decisions",
            room,
            None,
            Some(&brief),
            &env_run,
        );
        if let Some(sec) = recall.section {
            brief.push_str("\n\n");
            brief.push_str(&sec);
        }
    }
    let sanitized =
        mh_core::velum::fence::defang_prompt_sentinels(&mh_core::redact::redact_secrets(&brief));
    mh_core::text::shape_text_fenced(
        &sanitized,
        POST_COMPACT_MAX_CHARS,
        "Call harness_brief with verbose: true for full context.",
    )
}

/// Build a `<1,000`-token portable vendor-agnostic Markdown brief for any AI
/// model (`mem-harness brief --repo <path> --markdown`).
pub fn build_portable_markdown_brief(
    cfg: &Config,
    project: &Path,
    agent: &str,
    run: &Runner<'_>,
) -> String {
    let repo_name = project
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repository");
    let git_head = run(
        "git",
        &[
            "-c",
            "core.fsmonitor=false",
            "--no-optional-locks",
            "rev-parse",
            "--short",
            "HEAD",
        ],
        project,
        Duration::from_secs(3),
    )
    .ok()
    .filter(|o| o.code == Some(0))
    .map(|o| o.stdout.trim().to_string())
    .filter(|s| !s.is_empty());
    let git_dirty = run(
        "git",
        &[
            "-c",
            "core.fsmonitor=false",
            "--no-optional-locks",
            "status",
            "--porcelain",
        ],
        project,
        Duration::from_secs(3),
    )
    .ok()
    .filter(|o| o.code == Some(0))
    .map(|o| o.stdout.lines().filter(|l| !l.trim().is_empty()).count())
    .unwrap_or(0);

    let mut out = format!("# Portable Engineering Brief — {repo_name}\n\n");
    out.push_str(&format!("- **Repository:** `{}`", project.display()));
    if let Some(sha) = git_head {
        out.push_str(&format!(" | **HEAD:** `{sha}`"));
    }
    out.push_str(&format!(" | **Uncommitted files:** {git_dirty}\n"));

    let sl = crate::protect::spec_lock::summary(project);
    if sl.damaged {
        let raw_err = sl
            .error
            .as_deref()
            .unwrap_or("corrupt `.sigillum/spec-lock.manifest`");
        let safe_err = mh_core::text::shown(
            &mh_core::text::neutralize_untrusted_inline(raw_err),
            300,
            "harness_status",
        );
        out.push_str(&format!("- **Spec-Lock ERROR (damaged):** {safe_err}\n"));
    } else if sl.configured {
        out.push_str(&format!(
            "- **Spec-Lock:** {} locked path(s) in `.sigillum/spec-lock.manifest`\n",
            sl.locked_count
        ));
    }

    let harness = mh_core::inbox::harness_dir(project);
    let extras = Extras {
        max_chars: Some(PORTABLE_MARKDOWN_MAX_CHARS.saturating_sub(out.len() + 200)),
        ..Extras::default()
    };
    let core = compose_brief_extras(cfg, project, agent, run, &extras);
    if !core.trim().is_empty() {
        // Strip the host-specific top `# Mem-Harness brief for ...` line so the
        // portable export stays clean and vendor-agnostic.
        let body = core
            .strip_prefix("# Mem-Harness brief for ")
            .and_then(|rest| rest.split_once('\n'))
            .map(|(_, b)| b.trim_start_matches('\n'))
            .unwrap_or(core.as_str());
        if !body.trim().is_empty() {
            out.push('\n');
            out.push_str(body);
        }
    }
    if let Some(h) = harness.as_deref() {
        let ctx = crate::verdict::Ctx {
            project,
            harness: Some(h),
            run,
            now: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        let gate_lines = crate::verdict::brief_lines(&ctx);
        if !gate_lines.is_empty() {
            out.push_str("\n\n## Open Gate Blockers\n");
            out.push_str(&gate_lines.join("\n"));
        }
    }
    let sanitized =
        mh_core::velum::fence::defang_prompt_sentinels(&mh_core::redact::redact_secrets(&out));
    mh_core::text::shape_text_fenced(
        &sanitized,
        PORTABLE_MARKDOWN_MAX_CHARS,
        "Run `mem-harness brief --repo <path>` for full untruncated output.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_markdown_and_post_compact_stay_strictly_within_token_budgets() {
        let dir = std::env::temp_dir().join(format!("mh-port-brief-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".swarmnotes")).unwrap();
        std::fs::write(
            dir.join(".swarmnotes/r-1.md"),
            "---\nkind: constraint\nsummary: Keep zero external deps.\nstatus: active\n---\nBody\n",
        )
        .unwrap();
        let cfg = Config::builtin();
        let no_cmd = |p: &str, _: &[&str], _: &Path, _: Duration| Err(format!("{p} missing"));

        let compact = build_post_compact_brief(&cfg, &dir, "main", None, &no_cmd);
        assert!(compact.len() <= POST_COMPACT_MAX_CHARS, "{}", compact.len());
        assert!(compact.contains("Keep zero external deps."), "{compact}");

        let md = build_portable_markdown_brief(&cfg, &dir, "main", &no_cmd);
        assert!(md.len() <= PORTABLE_MARKDOWN_MAX_CHARS, "{}", md.len());
        assert!(md.contains("# Portable Engineering Brief"), "{md}");
        assert!(md.contains("Keep zero external deps."), "{md}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
