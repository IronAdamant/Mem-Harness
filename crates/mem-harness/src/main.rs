//! `mem-harness`: one MCP server and one set of hooks in front of the
//! nineteen suite tools (14 core + 5 optional Phase 5). See DESIGN.md.

mod agy_install;
mod doctor_checks;
mod gate_cmd;
mod measure_cmd;

mod cmd_doctor;
mod cmd_hook;
mod cmd_install;
mod cmd_tools;
use cmd_doctor::cmd_doctor;
use cmd_hook::{cmd_brief, cmd_hook, cmd_ownership};
use cmd_install::cmd_install;
use cmd_tools::{cmd_env, cmd_projects, cmd_read_only, cmd_used_tools};
use mh_core::{config, identity, project, Config, HostKind};
use mh_json::Value;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

pub(crate) const OPTIONAL_PHASE5_BACKENDS: &[&str] =
    &["certum", "limes", "bilanx", "fabrica", "legatus"];

const USAGE: &str = "\
mem-harness: one MCP server and one set of hooks for the suite tools

Usage:
  mem-harness mcp [--host agy|claude|generic]
                                        serve MCP on stdio (lazy-spawn + disk schema cache)
  mem-harness hook [--host auto|claude|agy] <event>
                                        run a host lifecycle hook; event: session-start | prompt-submit |
                                        pre-invocation | pre-tool | post-tool | subagent-start |
                                        pre-compact | post-compact | stop | subagent-stop
  mem-harness brief [--repo PATH] [--markdown] [--allow-home-root] [--agent NAME]
                                        print the merged compaction brief (or <1,000-token portable Markdown)
  mem-harness init                      create the Relatum, Libellus and Adsertio stores here if missing
  mem-harness ownership                 print who owns each feature and what is hidden where
  mem-harness doctor [--host agy|claude|generic] [--json]
                                        check config, project, every backend's binary, readiness, annotations,
                                        shadow copies, PreToolUse matcher, and 5-state tool_ledger
  mem-harness read-only-tools [--host agy|claude|generic] [--json]
                                        print the host-aware allow-list line of read-only tools
  mem-harness used-tools [--sessions N] [--top N] [--curated] [--json]
                                        this project's tools by calls in its newest N saved sessions (default
                                        all kept, 20), or the curated short list for this project (--curated):
                                        the fixed tools plus those it used most and those a fix line names
  mem-harness env [--powershell]        print the store variables, to run the tools by hand with the same stores
  mem-harness gate status [--json]      list standing reviewer-gate verdicts and waivers
  mem-harness gate waive --worktree PATH --base REF --head REF --reason TEXT
                                        person-only waiver for one diff (terminal required)
  mem-harness measure [--since TIME] [--lane TEXT] [--agent-type TEXT] [--json]
                                        summarize sub-agent runs (tokens, turns, wall time, backend calls)
  mem-harness projects                  list the projects with stores kept by the harness
  mem-harness projects move OLD NEW     carry a renamed or moved project's stores to its new path
  mem-harness projects forget PROJECT   delete a project's stores (PROJECT: its path or id)
  mem-harness install [--host claude|agy] [--out DIR]
                                        print Claude Code settings or write an AGY plugin directory
  mem-harness print-config              print the built-in harness.json (copy to ~/.mem-harness/harness.json to edit)
  mem-harness --version

Config: $MEM_HARNESS_CONFIG (an absolute path) or ~/.mem-harness/harness.json, else built in.
A project's .mem-harness/harness.json may set only: profile, brief, main_agent, listed_tools.
listed_tools: the tools to list (names, or `<backend>_*`); the rest stay on, through harness_call.
Environment: MEM_HARNESS_CONFIG, MEM_HARNESS_PROFILE (profile), MEM_HARNESS_PROJECT (project root).";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let rest = &args[1..];
    let result = match cmd {
        "mcp" => cmd_mcp(rest),
        "hook" => return cmd_hook(rest),
        "brief" => cmd_brief(rest),
        "ownership" => no_args(rest).and_then(|_| cmd_ownership()),
        "init" => no_args(rest).and_then(|_| cmd_init()),
        "doctor" => return cmd_doctor(rest),
        "read-only-tools" => cmd_read_only(rest),
        "used-tools" => cmd_used_tools(rest),
        "install" => cmd_install(rest),
        "gate" => gate_cmd::cmd_gate(rest),
        "measure" => measure_cmd::cmd_measure(rest),
        "env" => cmd_env(rest),
        "projects" => cmd_projects(rest),
        "print-config" => no_args(rest).map(|_| print!("{}", config::DEFAULT_JSON)),
        "--version" | "-V" | "version" => {
            println!("mem-harness {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => {
            eprintln!("unknown command {other:?}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mem-harness: {e}");
            ExitCode::FAILURE
        }
    }
}

fn no_args(rest: &[String]) -> Result<(), String> {
    match rest.first() {
        None => Ok(()),
        Some(a) => Err(format!("unexpected argument {a:?}")),
    }
}

pub(crate) fn load() -> Result<(PathBuf, Config), String> {
    let root = project::root()?;
    let cfg = Config::load(&root)?;
    Ok((root, cfg))
}

fn text_result(text: String) -> Value {
    Value::obj(vec![(
        "content",
        Value::Array(vec![Value::obj(vec![
            ("type", Value::str("text")),
            ("text", Value::str(text)),
        ])]),
    )])
}

fn schema(props: Vec<(&str, Value)>, required: &[&str]) -> Value {
    Value::obj(vec![
        ("type", Value::str("object")),
        ("properties", Value::obj(props)),
        (
            "required",
            Value::Array(required.iter().map(|r| Value::str(*r)).collect()),
        ),
        ("additionalProperties", Value::Bool(false)),
    ])
}

fn string_prop(desc: &str) -> Value {
    Value::obj(vec![
        ("type", Value::str("string")),
        ("description", Value::str(desc)),
    ])
}

fn bool_prop(desc: &str) -> Value {
    Value::obj(vec![
        ("type", Value::str("boolean")),
        ("description", Value::str(desc)),
    ])
}

pub(crate) fn natives(root: Option<&Path>, cfg: &Config) -> Vec<mh_proxy::NativeTool> {
    let brief_root = root.map(Path::to_path_buf);
    let brief_cfg = cfg.clone();
    let brief = mh_proxy::NativeTool {
        def: Value::obj(vec![
            ("name", Value::str("harness_brief")),
            (
                "description",
                Value::str(
                    "Fresh repo-scoped brief (rules, notes, claims, readiness, spec-lock, recall-sync). \
                     Params: agent?, project_root?, markdown? (bool, <1,000-token portable Markdown), \
                     verbose? (bool, default false -> <800-token compact brief).",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("agent", string_prop("Agent name; default main. Sub-agents pass their own.")),
                        ("project_root", string_prop("Target git repository/worktree root (refuses $HOME, system dirs, and external non-git dirs).")),
                        ("markdown", bool_prop("Return <1,000-token vendor-agnostic portable Markdown export.")),
                        ("verbose", bool_prop("Return full untruncated brief (default false, <800-token compact).")),
                    ],
                    &[],
                ),
            ),
            ("annotations", Value::obj(vec![("readOnlyHint", Value::Bool(true))])),
        ]),
        run: Arc::new(move |args: Value| {
            let agent = args
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or(&brief_cfg.main_agent)
                .to_string();
            if !identity::valid_agent(&agent) {
                let shown = mh_core::text::summary(&agent, 256);
                return Err(format!(
                    "invalid agent {shown:?}: lowercase letters, digits and '-'"
                ));
            }
            let route = mh_proxy::resolve_required_route(
                &args,
                brief_root.as_deref(),
                project::allow_home_root_env(),
                true,
            )?;
            let target_root = route.project_root.ok_or_else(|| {
                "harness_brief requires a git repository `project_root` (proxy started outside a repository)".to_string()
            })?;
            let markdown = args
                .get("markdown")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let verbose = args
                .get("verbose")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let target_env = brief_cfg.storage_env(&target_root);
            let brief_cfg_ref = &brief_cfg;
            let target_ref = &target_root;
            let scoped_run =
                move |prog: &str, args: &[&str], cwd: &Path, timeout: std::time::Duration| {
                    let mut env = target_env.clone();
                    env.extend(brief_cfg_ref.command_env(prog, target_ref));
                    mh_hooks::run_command_env(prog, args, cwd, timeout, &env)
                };
            let out = if markdown {
                mh_hooks::portable_brief::build_portable_markdown_brief(
                    &brief_cfg,
                    &target_root,
                    &agent,
                    &scoped_run,
                )
            } else if verbose {
                mh_hooks::compose_brief_with(&brief_cfg, &target_root, &agent, &scoped_run)
            } else {
                let harness = mh_core::inbox::harness_dir(&target_root);
                mh_hooks::portable_brief::build_post_compact_brief(
                    &brief_cfg,
                    &target_root,
                    &agent,
                    harness.as_deref(),
                    &scoped_run,
                )
            };
            Ok(text_result(out))
        }),
    };
    let init_root = root.map(Path::to_path_buf);
    let init_stores = cfg.stores.clone();
    let init = mh_proxy::NativeTool {
        def: Value::obj(vec![
            ("name", Value::str("harness_init")),
            (
                "description",
                Value::str(
                    "Create every missing note, board and claim store (Relatum, Libellus, Adsertio) in this project at once; existing stores are never touched. Params: project_root?.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![(
                        "project_root",
                        string_prop("Target git repository root (refuses $HOME, system dirs, and external non-git dirs)."),
                    )],
                    &[],
                ),
            ),
        ]),
        run: Arc::new(move |args: Value| {
            let route = mh_proxy::resolve_required_route(
                &args,
                init_root.as_deref(),
                project::allow_home_root_env(),
                true,
            )?;
            let target_root = route.project_root.ok_or_else(|| {
                "harness_init requires a git repository `project_root`".to_string()
            })?;
            Ok(text_result(init_report(&target_root, &init_stores)))
        }),
    };
    let measure = measure_cmd::native_tool(root);
    vec![brief, init, measure]
}

fn init_report(root: &Path, stores: &[config::StoreSpec]) -> String {
    let out = mh_hooks::stores::init(stores, root, &mh_hooks::run_command);
    let rows: Vec<Value> = out
        .iter()
        .map(|(tool, outcome)| {
            Value::obj(vec![
                ("tool", Value::str(*tool)),
                ("store", Value::str(outcome.clone())),
            ])
        })
        .collect();
    Value::obj(vec![
        ("project", Value::str(root.display().to_string())),
        ("stores", Value::Array(rows)),
    ])
    .to_json()
}

fn cmd_init() -> Result<(), String> {
    let (root, cfg) = load()?;
    prepare(&root, &cfg);
    let out = mh_hooks::stores::init(&cfg.stores, &root, &mh_hooks::run_command);
    let mut failed = false;
    for (tool, outcome) in &out {
        failed |= outcome.starts_with("failed");
        println!("{tool:<9} {outcome}");
    }
    if failed {
        Err("some stores could not be created".into())
    } else {
        Ok(())
    }
}

/// Before running anything for the project: commands the harness runs get
/// the backends' store variables, the project's store folders are
/// recorded, and the store folder names are kept out of git. Problems
/// here are reported, never fatal.
pub(crate) fn prepare(root: &Path, cfg: &Config) {
    child_env(root, cfg);
    let mut kinds: Vec<mh_core::storage::Kind> = Vec::new();
    for st in cfg.backends.iter().filter_map(|b| b.storage.as_ref()) {
        if !kinds.contains(&st.kind) {
            kinds.push(st.kind);
        }
    }
    for k in kinds {
        if let Err(e) = mh_core::storage::record(k, root) {
            eprintln!("mem-harness: {e}");
        }
    }
    match mh_core::storage::ensure_git_exclude_noted(root, &cfg.git_exclude) {
        // A linked worktree wrote the shared file: the next session start says so.
        Ok(Some(line)) => {
            if let Some(h) = mh_core::inbox::harness_dir(root) {
                if let Err(e) = mh_core::inbox::add_setup_note(&h, &line) {
                    eprintln!("mem-harness: {e}");
                }
            }
        }
        Ok(None) => {}
        Err(e) => {
            if !is_fenced_git_ro_error(mh_core::HostKind::wrapped_sandbox_tier().is_some(), &e) {
                eprintln!("mem-harness: {e}");
            }
        }
    }
}

pub(crate) fn is_fenced_git_ro_error(wrapped: bool, err: &str) -> bool {
    if !wrapped {
        return false;
    }
    let lo = err.to_ascii_lowercase();
    lo.contains("operation not permitted")
        || lo.contains("permission denied")
        || lo.contains("access is denied")
}

/// The environment of every command the harness runs: the store variables
/// and MEM_HARNESS=1; a tool's own CLI also its MEM_HARNESS_TOOL_PREFIX
/// (contract C3). No file work.
pub(crate) fn child_env(root: &Path, cfg: &Config) {
    let mut common = cfg.storage_env(root);
    common.push(("MEM_HARNESS".to_string(), "1".to_string()));
    mh_hooks::set_child_env(common);
    mh_hooks::set_program_env(
        cfg.backends
            .iter()
            .filter_map(|b| {
                let cli = b.ready.as_ref()?.command.first()?;
                let stem = Path::new(cli).file_stem()?.to_string_lossy().to_lowercase();
                Some((stem, cfg.harness_env(&b.name)))
            })
            .collect(),
    );
}

pub(crate) fn parse_optional_host_flag(
    rest: &[String],
    allow_json: bool,
) -> Result<(Option<HostKind>, bool), String> {
    let mut host: Option<HostKind> = None;
    let mut json = false;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--json" if allow_json => {
                json = true;
                i += 1;
            }
            "--host" => {
                let Some(val) = rest.get(i + 1) else {
                    return Err("missing value for --host (use agy, claude or generic)".into());
                };
                host = Some(HostKind::parse(val).ok_or_else(|| {
                    format!("unknown --host {val:?}; use agy, claude or generic")
                })?);
                i += 2;
            }
            s if s.starts_with("--host=") => {
                let val = &s["--host=".len()..];
                host = Some(HostKind::parse(val).ok_or_else(|| {
                    format!("unknown --host {val:?}; use agy, claude or generic")
                })?);
                i += 1;
            }
            other => return Err(format!("unexpected argument {other:?}")),
        }
    }
    Ok((host, json))
}

fn cmd_mcp(rest: &[String]) -> Result<(), String> {
    let (host_flag, _) = parse_optional_host_flag(rest, false)?;
    // Windows: the backends must not hold Claude Code's or AGY's pipes to us.
    mh_sys::stop_std_inheritance();
    // Install async-signal-safe SIGTERM/SIGINT shutdown flag so `mem-harness mcp`
    // reaps in-flight backends cleanly instead of leaving orphans on signal.
    mh_sys::install_shutdown_signal_flag();
    // Bug 1: when started from `$HOME` or a filesystem root (common in multi-workspace
    // AGY launches), do NOT bind or index `$HOME` â€” start with `project: None` and
    // route each call dynamically via per-call `project_root`.
    let (project_opt, cfg) = match project::root() {
        Ok(root) => {
            let cfg = Config::load(&root)?;
            prepare(&root, &cfg);
            (Some(root), cfg)
        }
        Err(e)
            if e.to_ascii_lowercase().contains("home")
                || e.to_ascii_lowercase().contains("filesystem root") =>
        {
            let dummy = std::env::temp_dir().join("mem-harness-no-project-root");
            let cfg = Config::load(&dummy)?;
            (None, cfg)
        }
        Err(e) => return Err(e),
    };
    let host_profile = cfg.host_profile(host_flag);
    let natives = natives(project_opt.as_deref(), &cfg);
    let input = std::io::BufReader::new(std::io::stdin());
    mh_proxy::serve_for_host(
        cfg,
        project_opt,
        host_profile,
        natives,
        input,
        std::io::stdout(),
    )
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
