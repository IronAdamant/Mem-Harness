//! `mem-harness`: one MCP server and one set of hooks in front of the
//! fourteen suite tools. See DESIGN.md.

mod agy_install;
mod doctor_checks;
mod gate_cmd;
mod measure_cmd;

use mh_core::{config, identity, project, Config};
use mh_json::Value;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

const USAGE: &str = "\
mem-harness: one MCP server and one set of hooks for the suite tools

Usage:
  mem-harness mcp                       serve MCP on stdio (Claude Code, AGY, any MCP client)
  mem-harness hook [--host auto|claude|agy] <event>
                                        run a host lifecycle hook; event: session-start | prompt-submit |
                                        pre-invocation | pre-tool | post-tool | subagent-start |
                                        pre-compact | post-compact | stop | subagent-stop
  mem-harness brief [--agent NAME]      print the merged compaction brief
  mem-harness init                      create the Relatum, Libellus and Adsertio stores here if missing
  mem-harness ownership                 print who owns each feature and what is hidden where
  mem-harness doctor [--json]           check config, project, every backend's binary, readiness, annotations,
                                        shadow copies, PreToolUse matcher, and 5-state tool_ledger
  mem-harness read-only-tools [--json]  print the allow-list line of read-only tools for an agent definition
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
        "mcp" => no_args(rest).and_then(|_| cmd_mcp()),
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

fn load() -> Result<(PathBuf, Config), String> {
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

fn natives(root: &Path, cfg: &Config) -> Vec<mh_proxy::NativeTool> {
    let brief_root = root.to_path_buf();
    let brief_cfg = cfg.clone();
    let brief = mh_proxy::NativeTool {
        def: Value::obj(vec![
            ("name", Value::str("harness_brief")),
            (
                "description",
                Value::str(
                    "The merged brief (Libellus notes and board, Relatum rules, unverified or refuted Adsertio claims, open Chisel issues), read fresh. Call after compaction or when unsure what was decided.",
                ),
            ),
            ("inputSchema", schema(vec![("agent", string_prop("Agent name; default main. Sub-agents pass their own."))], &[])),
            ("annotations", Value::obj(vec![("readOnlyHint", Value::Bool(true))])),
        ]),
        run: Arc::new(move |args: Value| {
            let agent = args.get("agent").and_then(Value::as_str).unwrap_or(&brief_cfg.main_agent).to_string();
            if !identity::valid_agent(&agent) {
                return Err(format!("invalid agent {agent:?}: lowercase letters, digits and '-'"));
            }
            Ok(text_result(mh_hooks::compose_brief(&brief_cfg, &brief_root, &agent)))
        }),
    };
    let init_root = root.to_path_buf();
    let init_stores = cfg.stores.clone();
    let init = mh_proxy::NativeTool {
        def: Value::obj(vec![
            ("name", Value::str("harness_init")),
            (
                "description",
                Value::str(
                    "Create every missing note, board and claim store (Relatum, Libellus, Adsertio) in this project at once; existing stores are never touched. Current tools make their store on first write, so call this only when an older one refuses a write because its store is missing.",
                ),
            ),
            ("inputSchema", schema(vec![], &[])),
        ]),
        run: Arc::new(move |_args: Value| Ok(text_result(init_report(&init_root, &init_stores)))),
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
fn prepare(root: &Path, cfg: &Config) {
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
        Err(e) => eprintln!("mem-harness: {e}"),
    }
}

/// The environment of every command the harness runs: the store variables
/// and MEM_HARNESS=1; a tool's own CLI also its MEM_HARNESS_TOOL_PREFIX
/// (contract C3). No file work.
fn child_env(root: &Path, cfg: &Config) {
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

fn cmd_mcp() -> Result<(), String> {
    // Windows: the backends must not hold Claude Code's pipes to us.
    mh_sys::stop_std_inheritance();
    let (root, cfg) = load()?;
    prepare(&root, &cfg);
    let natives = natives(&root, &cfg);
    let input = std::io::BufReader::new(std::io::stdin());
    mh_proxy::serve(cfg, root, natives, input, std::io::stdout())
}

/// Parse `hook [--host auto|claude|agy] <event>`.
fn parse_hook_args(rest: &[String]) -> Result<(String, String), String> {
    let mut host = "auto".to_string();
    let mut event: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--host" => {
                let Some(val) = rest.get(i + 1) else {
                    return Err("missing value for --host (use auto, claude or agy)".into());
                };
                host = val.to_ascii_lowercase();
                i += 2;
            }
            s if s.starts_with("--host=") => {
                host = s["--host=".len()..].to_ascii_lowercase();
                i += 1;
            }
            arg => {
                if event.is_some() {
                    return Err(format!("unexpected argument {arg:?}"));
                }
                event = Some(arg.to_string());
                i += 1;
            }
        }
    }
    if !matches!(host.as_str(), "auto" | "claude" | "agy") {
        return Err(format!("unknown --host {host:?}; use auto, claude or agy"));
    }
    let Some(ev) = event else {
        return Err(format!("give an event: {}", mh_hooks::hook::EVENTS));
    };
    Ok((host, ev))
}

/// Fail-open fallback JSON for AGY when an unexpected error or panic occurs.
fn agy_fallback(event: &str) -> &'static str {
    match event {
        "pre-tool" | "stop" | "subagent-stop" => r#"{"decision":"allow"}"#,
        _ => "{}",
    }
}

/// A hook never stops the session: errors go to stderr and the exit code is 0.
fn cmd_hook(rest: &[String]) -> ExitCode {
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: mem-harness hook [--host auto|claude|agy] <event>\n\n\
             Events: {} (and pre-invocation for AGY)\n\
             Reads the host hook JSON payload from stdin and writes hook JSON to stdout.",
            mh_hooks::hook::EVENTS
        );
        return ExitCode::SUCCESS;
    }
    // Windows: what a hook command leaves running must not hold the host's
    // pipes to us (see mh_hooks::run).
    mh_sys::stop_std_inheritance();
    let (host, event) = match parse_hook_args(rest) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("mem-harness hook: {e}");
            return ExitCode::SUCCESS;
        }
    };
    let mut stdin = String::new();
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut stdin);
    let is_agy = host == "agy"
        || (host == "auto" && (event == "pre-invocation" || mh_hooks::agy::is_agy_payload(&stdin)));
    // A hook never stops the session, even if something panics.
    let ran = std::panic::catch_unwind(|| {
        let root_res = if is_agy {
            match mh_hooks::agy::project_root_from_stdin(&stdin) {
                Some(dir) => project::root_from(&dir),
                None => project::root(),
            }
        } else {
            project::root()
        };
        root_res
            .and_then(|root| Config::load(&root).map(|cfg| (root, cfg)))
            .and_then(|(root, cfg)| {
                // PostToolUse runs after tool calls and starts no command:
                // it skips the environment and the project's bookkeeping.
                // PreToolUse (the write gate) runs before every edit and starts
                // one command: it gets the environment, no file work.
                match event.as_str() {
                    "post-tool" if !is_agy => {}
                    "post-tool" | "pre-tool" => child_env(&root, &cfg),
                    _ => prepare(&root, &cfg),
                }
                if is_agy {
                    mh_hooks::agy::run_agy_hook(&cfg, &root, &event, &stdin)
                } else {
                    mh_hooks::run_hook(&cfg, &root, &event, &stdin)
                }
            })
    })
    .unwrap_or_else(|_| Err("internal error (panic); please report it".to_string()));
    match ran {
        Ok(out) => {
            let mut so = std::io::stdout();
            let _ = so.write_all(out.as_bytes());
            if !out.ends_with('\n') {
                let _ = so.write_all(b"\n");
            }
        }
        Err(e) => {
            eprintln!("mem-harness hook {event}: {e}");
            if is_agy {
                let fallback = agy_fallback(&event);
                let mut so = std::io::stdout();
                let _ = so.write_all(fallback.as_bytes());
                let _ = so.write_all(b"\n");
            }
        }
    }
    ExitCode::SUCCESS
}

fn cmd_brief(rest: &[String]) -> Result<(), String> {
    let (root, cfg) = load()?;
    prepare(&root, &cfg);
    let agent = match rest {
        [] => cfg.main_agent.clone(),
        [flag, name] if flag == "--agent" => name.clone(),
        [one] if one.starts_with("--agent=") => one["--agent=".len()..].to_string(),
        _ => return Err("brief takes only --agent NAME".into()),
    };
    if !identity::valid_agent(&agent) {
        return Err(format!(
            "invalid agent {agent:?}: lowercase letters, digits and '-'"
        ));
    }
    println!("{}", mh_hooks::compose_brief(&cfg, &root, &agent));
    Ok(())
}

fn cmd_ownership() -> Result<(), String> {
    let (_, cfg) = load()?;
    println!("config: {}\n\nFeature owners:", cfg.source);
    for o in &cfg.ownership {
        println!("  {:<22} {:<9} {}", o.feature, o.owner, o.why);
    }
    println!("\nHidden per backend (computed):");
    for b in &cfg.backends {
        let hidden = cfg.disabled_in(&b.name);
        let how = if b.disable_env.is_empty() {
            "-".to_string()
        } else {
            b.disable_env.clone()
        };
        println!(
            "  {:<9} {:<25} {}",
            b.name,
            how,
            if hidden.is_empty() {
                "(nothing)".into()
            } else {
                hidden.join(",")
            }
        );
        if !b.hide_tools.is_empty() {
            println!(
                "  {:<9} {:<25} {}",
                "",
                "proxy hides",
                b.hide_tools.join(",")
            );
        }
        if !b.only_tools.is_empty() {
            println!(
                "  {:<9} {:<25} {}",
                "",
                "proxy shows only",
                b.only_tools.join(",")
            );
        }
    }
    if !cfg.routes.is_empty() {
        println!("\nRoutes:");
        for r in &cfg.routes {
            println!("  {:<48} -> {}", r.question, r.tool);
        }
    }
    Ok(())
}

fn cmd_doctor(rest: &[String]) -> ExitCode {
    let json = match rest {
        [] => false,
        [f] if f == "--json" => true,
        _ => {
            eprintln!("mem-harness doctor: takes only --json");
            return ExitCode::from(2);
        }
    };
    let root = match project::root() {
        Ok(r) => r,
        Err(e) => {
            if json {
                println!(
                    "{}",
                    Value::obj(vec![("ok", Value::Bool(false)), ("error", Value::str(e)),])
                        .to_json()
                );
            } else {
                println!("FAIL project: {e}");
            }
            return ExitCode::FAILURE;
        }
    };
    let cfg = match Config::load(&root) {
        Ok(c) => c,
        Err(e) => {
            if json {
                println!(
                    "{}",
                    Value::obj(vec![
                        ("project", Value::str(root.display().to_string())),
                        ("ok", Value::Bool(false)),
                        ("error", Value::str(e)),
                    ])
                    .to_json()
                );
            } else {
                println!("project: {}", root.display());
                println!("FAIL config: {e}");
            }
            return ExitCode::FAILURE;
        }
    };
    let mut ok = true;
    let mut missing_bins: Vec<String> = Vec::new();
    if !json {
        println!("project: {}", root.display());
        println!("ok   config: {}", cfg.source);
        if !root.join(".git").exists() {
            println!("warn project: no .git here; Chisel, Probatio and Trammel's ref checks need a git repository");
        }
    }
    for b in &cfg.backends {
        match project::find_command(&b.command, &root) {
            Some(p) => {
                if !json {
                    println!("ok   {:<9} {}", b.name, p.display());
                }
            }
            None => {
                ok = false;
                missing_bins.push(format!("{} ({})", b.name, b.command));
                if !json {
                    println!("FAIL {:<9} `{}` not on PATH or in ~/.cargo/bin; install it or change `command` in harness.json", b.name, b.command);
                }
            }
        }
    }
    for (cli, needs) in cfg.cli_commands() {
        if project::find_command(&cli, &root).is_none() {
            ok = false;
            missing_bins.push(format!("cli {cli} ({needs})"));
            if !json {
                println!("FAIL cli      `{cli}` not found; needed by {needs}");
            }
        }
    }
    for b in &cfg.backends {
        let Some(st) = &b.storage else { continue };
        match cfg.storage_dir(&b.name, &root) {
            Some(d) => {
                if !json {
                    println!(
                        "ok   store     {:<9} {} ({})",
                        b.name,
                        d.display(),
                        st.kind.as_str()
                    );
                }
            }
            None => {
                ok = false;
                if !json {
                    println!(
                        "FAIL store     {:<9} no home folder to keep its store in",
                        b.name
                    );
                }
            }
        }
    }
    // Shadow-copy ban (#9): flag stale workspace-local hook/rule copies and fail closed.
    let shadows = doctor_checks::find_shadow_copies(&root);
    if !shadows.is_empty() {
        ok = false;
    }
    if !json {
        if shadows.is_empty() {
            println!("ok   shadows   no workspace-local hook/rule shadow copies found");
        } else {
            for s in &shadows {
                println!("FAIL shadow    {}: {}", s.path, s.reason);
            }
        }
    }
    // Readiness, not liveness: can each backend answer for this project?
    prepare(&root, &cfg);
    let readiness = mh_hooks::ready::check(&cfg, &root);
    if !json {
        for r in &readiness {
            let tag = if r.ready == Some(true) {
                "ok  "
            } else {
                "warn"
            };
            println!("{tag} ready     {}", r.line());
            if let Some(line) = spend_feed_warning(r) {
                println!("{line}");
            }
        }
    }
    // Annotations: the read-only subset needs them (contract C4).
    let lists = list_backends(&cfg, &root);
    let probatio_rt: Vec<(String, String)> = readiness
        .iter()
        .find(|r| r.backend == "probatio")
        .map(|r| r.reviewer_tools.clone())
        .unwrap_or_default();
    let ro = read_only_of_with(&cfg, &root, &lists, &probatio_rt);
    let short_lines = short_list_lines(&cfg, &root, &lists, &ro);
    for (name, res) in &lists {
        if let Err(e) = res {
            ok = false;
            if !json {
                println!("FAIL server    {name}: {e}");
            }
        }
    }
    let ledger = doctor_checks::build_doctor_ledger(&cfg, &root, &readiness, &lists, &shadows);
    let matcher_warn = doctor_checks::check_claude_pre_tool_matcher(project::home().as_deref());
    if json {
        let mut out = Value::obj(vec![
            ("project", Value::str(root.display().to_string())),
            ("config", Value::str(cfg.source.clone())),
            ("ok", Value::Bool(ok)),
            (
                "missing_binaries",
                Value::Array(missing_bins.into_iter().map(Value::str).collect()),
            ),
            (
                "shadow_copies",
                Value::Array(
                    shadows
                        .iter()
                        .map(doctor_checks::ShadowCopy::to_value)
                        .collect(),
                ),
            ),
            ("tool_ledger", mh_core::contract::ledger_to_value(&ledger)),
            ("readiness", mh_hooks::ready::to_json(&readiness)),
            (
                "short_list",
                Value::Array(short_lines.into_iter().map(Value::str).collect()),
            ),
        ]);
        if let Some(ref w) = matcher_warn {
            out.set("pre_tool_matcher_warning", Value::str(w.clone()));
        }
        println!("{}", out.to_json());
    } else {
        if let Some(ref w) = matcher_warn {
            println!("{w}");
        }
        for (name, why) in &ro.unknown {
            println!("warn annotate   {name}: {why}");
        }
        for line in &short_lines {
            println!("{line}");
        }
        // Store folders left in the project by tools before the harness kept
        // them elsewhere (the opt-in memory stores are meant to be here).
        for name in &cfg.git_exclude {
            let name = name.trim_end_matches('/');
            let wanted =
                cfg.stores.iter().any(|st| st.dir == name) || NOT_OLD_STORES.contains(&name);
            if !wanted && root.join(name).exists() {
                println!(
                    "warn old store {} is no longer used (its store is kept outside the project now); delete it when you no longer need it",
                    root.join(name).display()
                );
            }
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Folders in `git_exclude` that are meant to be in the project: the
/// scratch folder the brief names, Probatio's own run output, and
/// Wikifier's map, which has no `storage` setting and is still kept in the
/// project (telling the user to delete it would delete the live map).
const NOT_OLD_STORES: &[&str] = &[".swarmwork", ".probatio", ".wikifier_staging"];

/// Libellus feeds spend from 1.5.0 (`spend --stdin`); an older one is
/// skipped by the stop hooks, said once here.
const SPEND_SINCE: (u64, u64, u64) = (1, 5, 0);

fn spend_feed_warning(r: &mh_hooks::ready::Readiness) -> Option<String> {
    if r.backend != "libellus" {
        return None;
    }
    let v = mh_hooks::ready::parse_version(r.version.as_deref()?)?;
    (v < SPEND_SINCE).then(|| {
        format!(
            "warn spend     libellus {}.{}.{} has no `spend --stdin`: token use is not fed to its ledger until it is 1.5.0 or later",
            v.0, v.1, v.2
        )
    })
}

/// Start every backend as the MCP server would (same command, store and
/// environment), list its tools, and stop it. All at once.
fn list_backends(cfg: &Config, root: &Path) -> Vec<(String, Result<Vec<Value>, String>)> {
    let sink: mh_backend::EventSink = Arc::new(|_: &str, _: mh_backend::BackendEvent| {});
    std::thread::scope(|scope| {
        let handles: Vec<_> = cfg
            .backends
            .iter()
            .map(|spec| {
                let sink = sink.clone();
                scope.spawn(move || {
                    let (spec, env) = cfg.launch(spec, root);
                    let b = mh_backend::build(&spec, env, root, sink)?;
                    let tools = b.list_tools().map_err(|e| e.to_string());
                    b.shutdown();
                    tools
                })
            })
            .collect();
        handles
            .into_iter()
            .zip(&cfg.backends)
            .map(|(h, b)| {
                let res = h
                    .join()
                    .unwrap_or_else(|_| Err("listing its tools panicked".to_string()));
                (b.name.clone(), res)
            })
            .collect()
    })
}

fn pairs_of(lists: &[(String, Result<Vec<Value>, String>)]) -> Vec<(&str, &[Value])> {
    lists
        .iter()
        .map(|(n, r)| (n.as_str(), r.as_deref().unwrap_or(&[])))
        .collect()
}

#[cfg(test)]
fn read_only_of(
    cfg: &Config,
    root: &Path,
    lists: &[(String, Result<Vec<Value>, String>)],
) -> mh_proxy::ReadOnly {
    read_only_of_with(cfg, root, lists, &[])
}

fn read_only_of_with(
    cfg: &Config,
    root: &Path,
    lists: &[(String, Result<Vec<Value>, String>)],
    probatio_rt: &[(String, String)],
) -> mh_proxy::ReadOnly {
    mh_proxy::read_only_with_reviewer_tools(cfg, &natives(root, cfg), &pairs_of(lists), probatio_rt)
}

/// `doctor`'s lines on the short list (`listed_tools`): how many tools it
/// lists of how many are on, each entry that matches nothing, and the
/// read-only tools it keeps out of a reviewer's allow-list. None without
/// a short list.
fn short_list_lines(
    cfg: &Config,
    root: &Path,
    lists: &[(String, Result<Vec<Value>, String>)],
    ro: &mh_proxy::ReadOnly,
) -> Vec<String> {
    if cfg.listed_tools.is_none() {
        return Vec::new();
    }
    let down: Vec<(String, String)> = lists
        .iter()
        .filter_map(|(n, r)| {
            r.as_ref()
                .err()
                .map(|e| (n.clone(), format!("listing failed: {e}")))
        })
        .collect();
    let v = mh_proxy::listing(cfg, &natives(root, cfg), &pairs_of(lists), &down);
    let n = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
    let mut out = vec![format!(
        "ok   tools     listed_tools lists {} of the {} tools that are on; the rest run through harness_call",
        n("listed"),
        n("on")
    )];
    for u in v
        .get("unmatched")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        out.push(format!(
            "warn tools     listed_tools {}",
            u.as_str().unwrap_or("")
        ));
    }
    if let Some(line) = ro.not_listed_line() {
        out.push(format!("warn tools     {line}"));
    }
    out
}

/// The text form of `read-only-tools`: the read-only line, then the
/// reviewer's line with the seeded-fault tools, which are not read-only,
/// and what each writes.
fn read_only_text(ro: &mh_proxy::ReadOnly) -> Vec<String> {
    let mut out = vec![
        ro.allow_line(),
        "# Read-only: paste the line above into an agent definition (.claude/agents/<name>.md) for a reviewer that seeds no faults.".to_string(),
    ];
    if !ro.seeded.is_empty() {
        out.push(ro.reviewer_line());
        out.push("# A lane reviewer that seeds faults (Probatio): the line above, which adds these tools. They are not read-only; each writes only Probatio's cache and its own out folder in the worktree:".to_string());
        for (n, w) in &ro.seeded {
            out.push(format!("#   {n}: {w}"));
        }
    }
    out
}

fn cmd_read_only(rest: &[String]) -> Result<(), String> {
    let json = match rest {
        [] => false,
        [f] if f == "--json" => true,
        _ => return Err("read-only-tools takes only --json".into()),
    };
    let (root, cfg) = load()?;
    prepare(&root, &cfg);
    let lists = list_backends(&cfg, &root);
    let probatio_rt: Vec<(String, String)> = mh_hooks::ready::check(&cfg, &root)
        .into_iter()
        .find(|r| r.backend == "probatio")
        .map(|r| r.reviewer_tools)
        .unwrap_or_default();
    let ro = read_only_of_with(&cfg, &root, &lists, &probatio_rt);
    if json {
        let mut v = Value::obj(vec![
            ("read_only_tools", ro.to_value()),
            ("allow_list", Value::str(ro.allow_line())),
            ("reviewer_allow_list", Value::str(ro.reviewer_line())),
            ("seeded_fault_tools", ro.seeded_value()),
        ]);
        if !ro.not_listed.is_empty() {
            let names = ro.not_listed.iter().cloned().map(Value::str).collect();
            v.set("read_only_not_listed", Value::Array(names));
        }
        let failed: Vec<Value> = lists
            .iter()
            .filter_map(|(n, r)| r.as_ref().err().map(|e| Value::str(format!("{n}: {e}"))))
            .collect();
        if !failed.is_empty() {
            v.set("not_listed", Value::Array(failed));
        }
        println!("{}", v.to_json());
        return Ok(());
    }
    for line in read_only_text(&ro) {
        println!("{line}");
    }
    if let Some(line) = ro.not_listed_line() {
        println!("# {line}");
    }
    for (name, res) in &lists {
        let count = ro
            .by_backend
            .iter()
            .find(|(b, _)| b == name)
            .map(|(_, v)| v.len())
            .unwrap_or(0);
        match (res, ro.unknown.iter().find(|(b, _)| b == name)) {
            (Err(e), _) => println!("# {name}: not listed: {e}"),
            (_, Some((_, why))) => println!("# {name}: {why}"),
            _ => println!("# {name}: {count} read-only tools"),
        }
    }
    Ok(())
}

fn cmd_used_tools(rest: &[String]) -> Result<(), String> {
    let (mut json, mut curated, mut sessions, mut top) =
        (false, false, mh_core::usage::KEEP, USED_TOP);
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "--curated" => curated = true,
            "--sessions" | "--top" => {
                let n = it
                    .next()
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| {
                        format!("{a} takes a number of 1 or more, for example `{a} 5`")
                    })?;
                if a == "--sessions" {
                    sessions = n;
                } else {
                    top = n;
                }
            }
            other => {
                return Err(format!(
                "unexpected argument {other:?}; used-tools takes --sessions N, --top N, --curated and --json"
            ))
            }
        }
    }
    if curated {
        // The fixed part plus what this project adds (its use, its fix
        // lines), as the server and the hooks compute it.
        let mut names: Vec<String> = mh_core::CURATED_LISTED_TOOLS
            .iter()
            .map(|t| t.to_string())
            .collect();
        if let Ok((root, cfg)) = load() {
            if let Some(h) = mh_core::inbox::harness_dir(&root) {
                for t in mh_core::config::curated_extras(&cfg, &h) {
                    if !names.contains(&t) {
                        names.push(t);
                    }
                }
            }
        }
        let fixed = mh_core::CURATED_LISTED_TOOLS.len();
        let added = names.len() - fixed;
        let curated_vals: Vec<Value> = names.into_iter().map(Value::str).collect();
        let setting = Value::obj(vec![("listed_tools", Value::Array(curated_vals))]);
        if json {
            let out = Value::obj(vec![
                ("preset", Value::str("curated")),
                (
                    "shorthand",
                    Value::obj(vec![("listed_tools", Value::str("curated"))]),
                ),
                ("setting", setting),
            ]);
            println!("{}", out.to_json());
        } else {
            println!("# The curated short list: {fixed} fixed tools, {added} more by this project's use and fix lines; only the ones that are on are listed, the rest run via harness_call:");
            println!(
                "# Shorthand: {{\"listed_tools\":\"curated\"}}  (or set MEM_HARNESS_SHORTLIST=1)"
            );
            println!("{}", setting.to_json());
        }
        return Ok(());
    }
    let root = project::root()?;
    let dir = mh_core::inbox::harness_dir(&root)
        .map(|h| mh_core::usage::dir(&h))
        .ok_or("no home folder to find the usage records in; set HOME (USERPROFILE on Windows) or MEM_HARNESS_DATA_DIR")?;
    let all = mh_core::usage::load_all(&dir);
    let read = &all[..all.len().min(sessions)];
    println!("{}", used_tools_report(&root, &dir, read, top, json));
    Ok(())
}

/// How many of the most called tools `used-tools` puts in the setting.
const USED_TOP: usize = 12;

/// `used-tools`: calls per tool over `sessions` (newest first), and the
/// `listed_tools` setting of the `top` most called.
fn used_tools_report(
    root: &Path,
    dir: &Path,
    sessions: &[mh_core::usage::Session],
    top: usize,
    json: bool,
) -> String {
    let totals = mh_core::usage::tool_totals(sessions);
    let pick: Vec<Value> = totals
        .iter()
        .take(top)
        .map(|(t, _)| Value::str(t.clone()))
        .collect();
    let setting = Value::obj(vec![("listed_tools", Value::Array(pick))]);
    let file = root.join(".mem-harness").join("harness.json");
    if json {
        let tools = totals
            .iter()
            .map(|(t, n)| {
                Value::obj(vec![
                    ("tool", Value::str(t.clone())),
                    ("calls", Value::int(*n as i64)),
                ])
            })
            .collect();
        return Value::obj(vec![
            ("project", Value::str(root.display().to_string())),
            ("records", Value::str(dir.display().to_string())),
            ("sessions", Value::int(sessions.len() as i64)),
            ("tools", Value::Array(tools)),
            (
                "setting",
                if totals.is_empty() {
                    Value::Null
                } else {
                    setting
                },
            ),
            ("file", Value::str(file.display().to_string())),
        ])
        .to_json();
    }
    if totals.is_empty() {
        return format!(
            "# No tool calls recorded for {} in {} ({} session{} read). The MCP server writes them while it runs; use the harness for a session, then run this again.",
            root.display(),
            dir.display(),
            sessions.len(),
            if sessions.len() == 1 { "" } else { "s" }
        );
    }
    let mut out = vec![format!(
        "# Calls per tool in the newest {} session{} of {}:",
        sessions.len(),
        if sessions.len() == 1 { "" } else { "s" },
        root.display()
    )];
    out.extend(totals.iter().map(|(t, n)| format!("{n:>7}  {t}")));
    out.push("# harness_* tools are always listed and are not counted here.".into());
    out.push(format!(
        "# The {} most called, as the setting to put in {} (or your own config):",
        totals.len().min(top),
        file.display()
    ));
    out.push(setting.to_json());
    out.join("\n")
}

fn cmd_env(rest: &[String]) -> Result<(), String> {
    let ps = match rest {
        [] => false,
        [f] if f == "--powershell" => true,
        _ => return Err("env takes only --powershell".into()),
    };
    let (root, cfg) = load()?;
    for (k, v) in cfg.storage_env(&root) {
        if ps {
            println!("$env:{k} = {}", ps_quote(&v));
        } else {
            println!("export {k}={}", sh_quote(&v));
        }
    }
    for b in &cfg.backends {
        if let (Some(st), Some(d)) = (&b.storage, cfg.storage_dir(&b.name, &root)) {
            if !st.arg.is_empty() {
                println!("# {}: pass {} {}", b.command, st.arg, d.display());
            }
        }
    }
    Ok(())
}

fn human(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / f64::from(1u32 << 30)),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / f64::from(1u32 << 20)),
        b => format!("{} KB", b.div_ceil(1024)),
    }
}

fn cmd_projects(rest: &[String]) -> Result<(), String> {
    match rest {
        [] => {
            let all = mh_core::storage::list();
            if all.is_empty() {
                println!("no stores kept by the harness yet");
            }
            for e in all {
                let state = if e.exists { "" } else { "  (project gone)" };
                println!(
                    "{:<5} {:>8}  {}  {}{state}",
                    e.kind.as_str(),
                    human(e.bytes),
                    e.id,
                    if e.path.is_empty() { "?" } else { &e.path }
                );
            }
            Ok(())
        }
        [cmd, old, new] if cmd == "move" => {
            for line in mh_core::storage::move_project(old, Path::new(new))? {
                println!("moved {line}");
            }
            Ok(())
        }
        [cmd, what] if cmd == "forget" => {
            for d in mh_core::storage::forget(what)? {
                println!("removed {}", d.display());
            }
            Ok(())
        }
        _ => Err("projects takes: nothing, move OLD NEW, or forget PROJECT".into()),
    }
}

/// The hook events `install` wires, as (settings key, matcher, mem-harness event).
const HOOKS: &[(&str, Option<&str>, &str)] = &[
    (
        "SessionStart",
        Some("startup|resume|clear|compact"),
        "session-start",
    ),
    ("UserPromptSubmit", None, "prompt-submit"),
    ("PreToolUse", Some(mh_hooks::hub::GATE_MATCHER), "pre-tool"),
    ("PostToolUse", None, "post-tool"),
    ("SubagentStart", None, "subagent-start"),
    ("PreCompact", None, "pre-compact"),
    ("PostCompact", None, "post-compact"),
    ("Stop", None, "stop"),
    ("SubagentStop", None, "subagent-stop"),
];

/// Whether `exe` lies in a one-off package runner's cache (`npx`, `pnpm
/// dlx`, `bunx`), which the runner may clear or replace at any time. Under
/// `npm install -g` the native binary sits at a path with no version in it
/// (`.../node_modules/@iron_adamant/mem-harness-<os>-<cpu>/mem-harness`),
/// which an upgrade keeps; a cache path does not survive.
fn in_runner_cache(exe: &Path) -> bool {
    let parts: Vec<String> = exe
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    parts.iter().enumerate().any(|(i, p)| {
        p == "_npx"
            || p.starts_with("bunx-")
            || (p == "dlx" && parts[..i].iter().any(|q| q.contains("pnpm")))
    })
}

const RUNNER_CACHE_WARNING: &str = "\
warning: this mem-harness runs from a package runner's cache (npx, pnpm dlx or bunx).
The path printed below stops working when that cache is cleared or the version changes,
and every hook would then fail. Install it for good and run install again:
  npm install -g @iron_adamant/mem-harness
  mem-harness install";

fn claude_hooks_json(exe: &str) -> Value {
    Value::obj(vec![(
        "hooks",
        Value::obj(
            HOOKS
                .iter()
                .map(|(key, matcher, event)| {
                    let mut entry = Vec::new();
                    if let Some(m) = matcher {
                        entry.push(("matcher", Value::str(*m)));
                    }
                    entry.push((
                        "hooks",
                        Value::Array(vec![Value::obj(vec![
                            ("type", Value::str("command")),
                            ("command", Value::str(exe)),
                            (
                                "args",
                                Value::Array(vec![Value::str("hook"), Value::str(*event)]),
                            ),
                        ])]),
                    ));
                    (*key, Value::Array(vec![Value::obj(entry)]))
                })
                .collect(),
        ),
    )])
}

fn cmd_install(rest: &[String]) -> Result<(), String> {
    let mut host = "claude".to_string();
    let mut out_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--host" => {
                let Some(val) = rest.get(i + 1) else {
                    return Err("install: missing value for --host (use claude or agy)".into());
                };
                host = val.to_ascii_lowercase();
                i += 2;
            }
            s if s.starts_with("--host=") => {
                host = s["--host=".len()..].to_ascii_lowercase();
                i += 1;
            }
            "--out" => {
                let Some(val) = rest.get(i + 1) else {
                    return Err("install: missing value for --out".into());
                };
                out_dir = Some(PathBuf::from(val));
                i += 2;
            }
            s if s.starts_with("--out=") => {
                out_dir = Some(PathBuf::from(&s["--out=".len()..]));
                i += 1;
            }
            other => {
                return Err(format!(
                    "install: unexpected argument {other:?} (use --host claude|agy [--out DIR])"
                ));
            }
        }
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot find own path: {e}"))?;
    if in_runner_cache(&exe) {
        eprintln!("{RUNNER_CACHE_WARNING}\n");
    }
    let exe = exe.display().to_string();
    if host == "agy" {
        let dir = out_dir.unwrap_or_else(|| std::env::temp_dir().join("mem-harness-agy-plugin"));
        agy_install::write_plugin(&dir, &exe)?;
        let shown = dir.display().to_string();
        let (q_dir, q_exe) = if cfg!(windows) {
            (ps_quote(&shown), ps_quote(&exe))
        } else {
            (sh_quote(&shown), sh_quote(&exe))
        };
        println!("# Wrote AGY hooks + rules plugin to {shown}");
        println!(
            "# 1. Register the MCP server globally (so AGY launches it in your active workspace):"
        );
        println!("agy mcp add mem-harness {q_exe} mcp\n");
        println!("# 2. Install the hooks + rules plugin into AGY (~/.gemini/config/plugins/mem-harness):");
        println!("agy plugin validate {q_dir} --strict");
        println!("agy plugin install {q_dir}\n");
        println!("# 3. Restart AGY; the mem-harness MCP server, native hooks and rules load automatically.");
        return Ok(());
    }
    if host != "claude" {
        return Err(format!(
            "install: unknown --host {host:?}; use claude or agy"
        ));
    }
    if out_dir.is_some() {
        return Err("install: --out is only used with --host agy".into());
    }
    let hooks = claude_hooks_json(&exe);
    if cfg!(windows) {
        let q = ps_quote(&exe);
        println!(
            "# 0. Back up both files first (PowerShell; Roll back in the README restores these):"
        );
        println!("$stamp = Get-Date -Format yyyyMMdd-HHmmss");
        println!(
            "Copy-Item \"$HOME\\.claude.json\" \"$HOME\\.claude.json.bak-mem-harness-$stamp\""
        );
        println!("Copy-Item \"$HOME\\.claude\\settings.json\" \"$HOME\\.claude\\settings.json.bak-mem-harness-$stamp\"\n");
        println!("# 1. Add the MCP server for every project (writes ~/.claude.json):");
        println!("claude mcp add --scope user mem-harness -- {q} mcp\n");
    } else {
        let q = sh_quote(&exe);
        println!("# 0. Back up both files first (Roll back in the README restores these):");
        println!("stamp=$(date +%Y%m%d-%H%M%S)");
        println!("cp ~/.claude.json ~/.claude.json.bak-mem-harness-$stamp");
        println!("cp ~/.claude/settings.json ~/.claude/settings.json.bak-mem-harness-$stamp\n");
        println!("# 1. Add the MCP server for every project (writes ~/.claude.json):");
        println!("claude mcp add --scope user mem-harness -- {q} mcp\n");
    }
    println!("#    and remove the per-tool servers it replaces, for example:");
    println!("#    claude mcp remove --scope user libellus   (likewise relatum, adsertio, chisel, ...)\n");
    println!("# 2. Merge this into ~/.claude/settings.json, replacing the Libellus and Adsertio hooks:\n{}\n", hooks.to_json());
    println!("# 3. Restart Claude Code; /mcp should show mem-harness connected.");
    println!("#    Old servers or hooks left in place show every tool and the brief twice.");
    Ok(())
}

/// Quote for a POSIX shell: `'...'`, with each `'` written `'\''`.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Quote for PowerShell: `'...'`, with each `'` doubled.
fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, tools: &[(&str, u64)]) -> mh_core::usage::Session {
        mh_core::usage::Session {
            id: id.into(),
            backends: vec![
                mh_core::usage::BackendUse {
                    name: "vigil".into(),
                    tools: tools.iter().map(|(t, n)| (t.to_string(), *n)).collect(),
                    ..Default::default()
                },
                mh_core::usage::BackendUse {
                    name: "harness".into(),
                    tools: vec![("harness_status".into(), 50)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    /// The owner's ask: the dozen in use, from the saved records, with
    /// the setting ready to paste.
    #[test]
    fn used_tools_ranks_calls_and_prints_the_setting() {
        let root = Path::new("proj");
        let dir = Path::new("rec");
        let s = [
            session("2-1", &[("vigil_stale", 3), ("vigil_list", 1)]),
            session("1-1", &[("vigil_stale", 2), ("vigil_show", 4)]),
        ];
        let text = used_tools_report(root, dir, &s, 2, false);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].contains("newest 2 sessions"), "{text}");
        assert_eq!(lines[1], "      5  vigil_stale");
        assert_eq!(lines[2], "      4  vigil_show");
        assert_eq!(lines[3], "      1  vigil_list");
        assert!(!text.contains("      50  harness_status"), "{text}");
        assert_eq!(
            *lines.last().unwrap(),
            r#"{"listed_tools":["vigil_stale","vigil_show"]}"#
        );
        // The setting is what a project file accepts.
        let mut v = mh_json::parse(config::DEFAULT_JSON).unwrap();
        let setting = mh_json::parse(lines.last().unwrap()).unwrap();
        v.set("listed_tools", setting.get("listed_tools").unwrap().clone());
        assert!(Config::from_json(&v.to_json(), "t").is_ok());
        let json = mh_json::parse(&used_tools_report(root, dir, &s[..1], 12, true)).unwrap();
        assert_eq!(json.get("sessions").and_then(Value::as_i64), Some(1));
        assert_eq!(
            json.get("setting").unwrap().to_json(),
            r#"{"listed_tools":["vigil_stale","vigil_list"]}"#
        );
        // No records: said, and no setting that would hide everything.
        let text = used_tools_report(root, dir, &[], 12, false);
        assert!(text.contains("No tool calls recorded") && !text.contains("listed_tools"));
        let json = mh_json::parse(&used_tools_report(root, dir, &[], 12, true)).unwrap();
        assert!(json.get("setting").unwrap().is_null());
    }

    /// doctor reports what the short list lists, and each entry that
    /// matches nothing, never silently.
    #[test]
    fn doctor_reports_the_short_list_and_names_that_match_nothing() {
        let tool = |n: &str, ro: bool| {
            mh_json::parse(&format!(
                r#"{{"name":"{n}","inputSchema":{{"type":"object"}},"annotations":{{"readOnlyHint":{ro}}}}}"#
            ))
            .unwrap()
        };
        let lists = vec![
            (
                "vigil".to_string(),
                Ok(vec![tool("vigil_stale", true), tool("vigil_kill", false)]),
            ),
            ("chisel".to_string(), Err("not found".to_string())),
        ];
        let root = Path::new("proj");
        let cfg = Config::builtin();
        let ro = read_only_of(&cfg, root, &lists);
        assert!(short_list_lines(&cfg, root, &lists, &ro).is_empty());
        let mut v = mh_json::parse(config::DEFAULT_JSON).unwrap();
        v.set(
            "listed_tools",
            mh_json::parse(r#"["vigil_kill", "vigil_stael", "chisel_*", "nobody_x"]"#).unwrap(),
        );
        let cfg = Config::from_json(&v.to_json(), "t").unwrap();
        let ro = read_only_of(&cfg, root, &lists);
        let lines = short_list_lines(&cfg, root, &lists, &ro).join("\n");
        assert!(
            lines.contains("lists 9 of the 10 tools that are on"),
            "{lines}"
        );
        assert!(
            lines.contains("vigil_stael: matches no tool that is on in vigil"),
            "{lines}"
        );
        assert!(
            lines.contains("chisel_*: chisel has not listed its tools (listing failed: not found)"),
            "{lines}"
        );
        assert!(lines.contains("nobody_x: names no backend"), "{lines}");
        assert!(lines.contains("1 read-only tool is not listed (listed_tools), so not in the allow-list: vigil_stale"), "{lines}");
        assert!(
            !ro.allow_line().contains("vigil_stale"),
            "{}",
            ro.allow_line()
        );
    }

    /// A lane reviewer seeds faults with Probatio (field report of
    /// 2026-12-11: "it is not on the reviewers' allowed list"). Its tools
    /// are not read-only, so they stay out of the read-only line and get
    /// a line and a class of their own, each with what it writes. The
    /// annotations are those of the Probatio 0.12.0 build's tools/list.
    #[test]
    fn a_reviewer_line_adds_the_seeded_fault_tools_and_the_read_only_line_stays_honest() {
        let tool = |n: &str, ro: Option<bool>| {
            let ann = ro.map_or(String::new(), |r| {
                format!(r#","annotations":{{"readOnlyHint":{r}}}"#)
            });
            mh_json::parse(&format!(
                r#"{{"name":"{n}","inputSchema":{{"type":"object"}}{ann}}}"#
            ))
            .unwrap()
        };
        let lists = vec![(
            "probatio".to_string(),
            Ok(vec![
                tool("mutate_diff", None),
                tool("mutate_patch", None),
                tool("mutate_run", None),
                tool("mutate_tally", Some(true)),
                tool("job_status", Some(true)),
                tool("cancel_job", None),
                tool("schema", Some(true)),
            ]),
        )];
        let root = Path::new("proj");
        let cfg = Config::builtin();
        let ro = read_only_of(&cfg, root, &lists);
        let read_only = ro.allow_line();
        assert!(read_only.contains("mcp__mem-harness__probatio_job_status"));
        assert!(!read_only.contains("probatio_mutate_diff"), "{read_only}");
        let reviewer = ro.reviewer_line();
        assert!(reviewer.starts_with(&read_only), "{reviewer}");
        for n in ["mutate_diff", "mutate_patch", "cancel_job"] {
            assert!(
                reviewer.contains(&format!("mcp__mem-harness__probatio_{n}")),
                "{reviewer}"
            );
        }
        assert!(!reviewer.contains("probatio_mutate_run"), "{reviewer}");
        let text = read_only_text(&ro).join("\n");
        assert!(text.contains(&reviewer), "{text}");
        assert!(
            text.contains("#   probatio_mutate_diff: with worktree_root and targetDir: its out folder in the worktree"),
            "{text}"
        );
        let seeded = ro.seeded_value();
        assert!(seeded
            .get("probatio_mutate_patch")
            .and_then(Value::as_str)
            .is_some_and(|w| w.contains("Probatio's cache")));
        // Probatio off: no reviewer line beyond the read-only one.
        let none = read_only_of(&cfg, root, &[]);
        assert_eq!(none.reviewer_line(), none.allow_line());
        assert_eq!(read_only_text(&none).len(), 2);
    }

    #[test]
    fn doctor_names_an_old_libellus_once_and_keeps_scratch_folders() {
        let r = |backend: &str, v: Option<&str>| mh_hooks::ready::Readiness {
            backend: backend.into(),
            cli: backend.into(),
            ready: None,
            state: "unknown".into(),
            summary: String::new(),
            fix: None,
            version: v.map(str::to_string),
            behind_commits: None,
            analysed_at: None,
            reviewer_tools: Vec::new(),
            groups_off: Vec::new(),
        };
        assert!(spend_feed_warning(&r("libellus", Some("1.4.1")))
            .unwrap()
            .contains("spend --stdin"));
        assert!(spend_feed_warning(&r("libellus", Some("1.5.0"))).is_none());
        assert!(spend_feed_warning(&r("libellus", None)).is_none());
        assert!(spend_feed_warning(&r("adsertio", Some("1.0.0"))).is_none());
        let cfg = Config::builtin();
        for dir in NOT_OLD_STORES {
            assert!(cfg.git_exclude.iter().any(|g| g == dir), "{dir}");
        }
        // Wikifier builds its map in the project on first use, so doctor
        // must not call that folder an old store.
        assert!(NOT_OLD_STORES.contains(&".wikifier_staging"));
        assert!(cfg.backend("wikifier").is_some_and(|b| b.storage.is_none()));
    }

    #[test]
    fn hooks_install_wires_every_event() {
        let events: Vec<&str> = HOOKS.iter().map(|(_, _, e)| *e).collect();
        for e in mh_hooks::hook::EVENTS
            .split([',', ' '])
            .filter(|w| !w.is_empty() && *w != "or")
        {
            assert!(events.contains(&e), "{e} is not wired by install");
        }
        assert!(HOOKS.iter().any(|(k, _, _)| *k == "PostToolUse"));
        // PreToolUse must fire for edit tools, shell tools (gate waive, sigillum, protected),
        // subagent dispatch tools (per-diff reviewer gate), and harness_measure wrappers.
        assert!(HOOKS.contains(&("PreToolUse", Some(mh_hooks::hub::GATE_MATCHER), "pre-tool")));
        let cfg_json = claude_hooks_json("mem-harness");
        let pre_matcher = cfg_json
            .get("hooks")
            .and_then(|h| h.get("PreToolUse"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|e| e.get("matcher"))
            .and_then(Value::as_str)
            .unwrap_or("");
        for tool in [
            "Write",
            "Edit",
            "MultiEdit",
            "NotebookEdit",
            "Agent",
            "Task",
            "SendMessage",
        ] {
            assert!(
                pre_matcher.split('|').any(|t| t == tool),
                "Claude PreToolUse matcher missing {tool}: {pre_matcher}"
            );
        }
    }

    #[test]
    fn runner_caches_are_told_apart_from_installs() {
        let p = |parts: &[&str]| -> PathBuf { parts.iter().collect() };
        let bin = "mem-harness";
        let plat = "mem-harness-linux-x64";
        let scope = "@iron_adamant";
        // npx caches: ~/.npm/_npx/<hash>/... and %LOCALAPPDATA%\npm-cache\_npx\...
        assert!(in_runner_cache(&p(&[
            "home",
            "u",
            ".npm",
            "_npx",
            "0a1b",
            "node_modules",
            scope,
            plat,
            bin
        ])));
        assert!(in_runner_cache(&p(&[
            "AppData",
            "Local",
            "npm-cache",
            "_NPX",
            "9f",
            "node_modules",
            scope,
            plat,
            bin
        ])));
        assert!(in_runner_cache(&p(&[
            "home",
            "u",
            ".cache",
            "pnpm",
            "dlx",
            "abc",
            "node_modules",
            scope,
            plat,
            bin
        ])));
        assert!(in_runner_cache(&p(&[
            "tmp",
            "bunx-501-@iron_adamant",
            "node_modules",
            scope,
            plat,
            bin
        ])));
        // Global installs, a project's node_modules, cargo and a release
        // archive are kept paths.
        for kept in [
            p(&[
                "usr",
                "local",
                "lib",
                "node_modules",
                scope,
                "mem-harness",
                "node_modules",
                scope,
                plat,
                bin,
            ]),
            p(&[
                "Users",
                "u",
                "AppData",
                "Roaming",
                "npm",
                "node_modules",
                scope,
                "mem-harness",
                "node_modules",
                scope,
                plat,
                bin,
            ]),
            p(&["home", "u", "proj", "node_modules", scope, plat, bin]),
            p(&["home", "u", ".cargo", "bin", bin]),
            p(&["home", "u", "dlx", bin]),
            p(&["home", "u", "my_npx_tools", bin]),
        ] {
            assert!(!in_runner_cache(&kept), "{}", kept.display());
        }
    }

    #[test]
    fn quoting_survives_quotes_and_spaces() {
        assert_eq!(sh_quote("/a b/c"), "'/a b/c'");
        assert_eq!(sh_quote("/it's/x"), "'/it'\\''s/x'");
        assert_eq!(ps_quote("C:\\it's"), "'C:\\it''s'");
    }

    #[test]
    fn sh_quote_round_trips_through_a_shell() {
        if cfg!(windows) {
            return;
        }
        for s in ["/it's here/x", "a\"b$c`d", "'; touch pwned; '"] {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf %s {}", sh_quote(s)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), s);
        }
    }
}
