//! 0-token conditional root activation (`IDEA-01`).
//!
//! When a root prompt is pure non-coding, non-repo Q&A (general knowledge,
//! prose drafting, greetings), emitting harness brief/rule context wastes
//! tokens and adds noise. This module classifies whether a user prompt needs
//! repository/coding harness activation, returning `false` so hooks emit `{}`
//! (0 tokens injected) on non-coding prompts while activating unconditionally
//! on coding, tooling, git, file, or empty/session-start prompts.

use mh_core::Config;

/// Lowercase coding, repository, build, test, and IronAdamant suite tokens
/// whose presence as a word activates root harness injection.
const CODING_WORDS: &[&str] = &[
    "git",
    "cargo",
    "rustc",
    "clippy",
    "rustfmt",
    "npm",
    "pnpm",
    "yarn",
    "node",
    "python",
    "pytest",
    "jest",
    "vitest",
    "go",
    "docker",
    "podman",
    "commit",
    "branch",
    "merge",
    "rebase",
    "diff",
    "patch",
    "pr",
    "pull",
    "push",
    "repo",
    "repository",
    "codebase",
    "workspace",
    "crate",
    "crates",
    "module",
    "package",
    "function",
    "struct",
    "enum",
    "trait",
    "impl",
    "class",
    "method",
    "variable",
    "type",
    "bug",
    "error",
    "panic",
    "crash",
    "exception",
    "stacktrace",
    "trace",
    "test",
    "tests",
    "testing",
    "lint",
    "linter",
    "build",
    "compile",
    "compiler",
    "refactor",
    "implement",
    "fix",
    "debug",
    "debugger",
    "review",
    "reviewer",
    "critic",
    "audit",
    "deploy",
    "migration",
    "schema",
    "endpoint",
    "api",
    "cli",
    "mcp",
    "hook",
    "hooks",
    "harness",
    "stele",
    "wikifier",
    "chisel",
    "trammel",
    "probatio",
    "adsertio",
    "libellus",
    "relatum",
    "sigillum",
    "vigil",
    "mnema",
    "atlas",
    "praxis",
    "velum",
    "coordinationhub",
    "worktree",
    "subagent",
    "lane",
    "brief",
    "write_set",
    "src",
    "docs",
    "code",
    "file",
    "files",
    "config",
    "json",
    "toml",
    "yaml",
    "sql",
    "script",
    "regex",
    "binary",
    "shell",
    "powershell",
    "bash",
    "endpoint",
    "database",
    "query",
    "index",
    "next",
    "continue",
    "proceed",
];

/// File extensions that unambiguously mark a code/config/project file mention.
const CODE_EXTS: &[&str] = &[
    ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".go", ".c", ".h", ".cc", ".cpp", ".hpp", ".cs",
    ".java", ".kt", ".swift", ".rb", ".php", ".toml", ".json", ".yaml", ".yml", ".md", ".sql",
    ".sh", ".ps1", ".bat", ".cmd", ".lock", ".cfg", ".ini", ".xml", ".html", ".css",
];

/// Returns `true` when `prompt` is a non-empty, pure non-coding / non-repo Q&A
/// prompt that needs zero harness context.
///
/// An empty or absent prompt returns `false` (default activate, e.g., bare
/// `SessionStart` payloads that carry no prompt text).
pub fn is_non_coding_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Inline code, symbol paths, operators, CLI flags, or slash paths activate.
    if trimmed.contains('`')
        || trimmed.contains("::")
        || trimmed.contains("->")
        || trimmed.contains("=>")
        || trimmed.contains("()")
        || trimmed.contains("#!")
        || trimmed.contains(" --")
        || trimmed.starts_with("--")
        || trimmed.starts_with('/')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    for raw in lower.split_whitespace() {
        let tok = raw.trim_matches(|c: char| ".,;:?!()[]{}<>\"'".contains(c));
        if tok.is_empty() {
            continue;
        }
        // Path separator inside a token (e.g., src/main.rs or crates\mh-core)
        // excluding prose fractions or common "and/or" pairs.
        if (tok.contains('/') || tok.contains('\\'))
            && !matches!(tok, "and/or" | "yes/no" | "true/false" | "pro/con" | "q/a")
            && !tok.starts_with("http://")
            && !tok.starts_with("https://")
        {
            return false;
        }
        if CODE_EXTS
            .iter()
            .any(|ext| tok.ends_with(ext) && tok.len() > ext.len())
        {
            return false;
        }
        // Snake_case identifiers (e.g. write_set, harness_status, foo_bar)
        if tok.contains('_')
            && tok
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return false;
        }
    }
    for word in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !word.is_empty() && CODING_WORDS.contains(&word) {
            return false;
        }
    }
    true
}

/// Whether root hook activation should emit harness context for `prompt`.
pub fn should_activate(cfg: &Config, prompt: Option<&str>) -> bool {
    if !cfg.brief.conditional_activation {
        return true;
    }
    match prompt {
        Some(p) if !p.trim().is_empty() => !is_non_coding_prompt(p),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_coding_prompts_skip_root_activation_with_zero_tokens() {
        let cfg = Config::builtin();
        for qa in [
            "What is the capital of France?",
            "Hello there!",
            "Draft a polite thank-you email to my manager.",
            "Explain the causes of the French Revolution in three paragraphs.",
            "Translate good morning into Japanese and Spanish.",
            "Give me a 5-day vegetarian meal plan.",
        ] {
            assert!(is_non_coding_prompt(qa), "should skip: {qa}");
            assert!(
                !should_activate(&cfg, Some(qa)),
                "should not activate: {qa}"
            );
        }
    }

    #[test]
    fn coding_repo_and_empty_prompts_activate() {
        let mut cfg = Config::builtin();
        for coding in [
            "",
            "Fix the borrow checker error in src/main.rs",
            "Run cargo test and check git diff",
            "Refactor `Config::load` to support negative triggers",
            "Why did harness_status report chisel stale?",
            "Review this PR before merge",
            "Add a unit test for write_set enforcement",
            "Check README.md and Cargo.toml",
            "Debug the panic in hook.rs",
        ] {
            assert!(
                should_activate(&cfg, Some(coding)),
                "should activate: {coding}"
            );
        }
        assert!(should_activate(&cfg, None));
        // Turning conditional_activation off activates even on pure Q&A.
        cfg.brief.conditional_activation = false;
        assert!(should_activate(
            &cfg,
            Some("What is the capital of France?")
        ));
    }
}
