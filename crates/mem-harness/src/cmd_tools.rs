use crate::cmd_doctor::{list_backends, read_only_of_for_host, read_only_text_for};
use crate::cmd_install::{ps_quote, sh_quote};
use crate::{load, parse_optional_host_flag, prepare};
use mh_core::project;
use mh_json::Value;
use std::path::Path;

pub(crate) fn cmd_read_only(rest: &[String]) -> Result<(), String> {
    let (host_flag, json) = parse_optional_host_flag(rest, true)?;
    let (root, cfg) = load()?;
    let profile = cfg.host_profile(host_flag);
    prepare(&root, &cfg);
    let lists = list_backends(&cfg, &root);
    let probatio_rt: Vec<(String, String)> = mh_hooks::ready::check(&cfg, &root)
        .into_iter()
        .find(|r| r.backend == "probatio")
        .map(|r| r.reviewer_tools)
        .unwrap_or_default();
    let ro = read_only_of_for_host(&cfg, &profile, &root, &lists, &probatio_rt);
    if json {
        let mut v = Value::obj(vec![
            ("host_profile", Value::str(profile.kind.as_str())),
            ("read_only_tools", ro.to_value()),
            ("allow_list", Value::str(ro.allow_line_for(&profile))),
            (
                "reviewer_allow_list",
                Value::str(ro.reviewer_line_for(&profile)),
            ),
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
    for line in read_only_text_for(&ro, &profile) {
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

pub(crate) fn cmd_used_tools(rest: &[String]) -> Result<(), String> {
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
pub(crate) const USED_TOP: usize = 12;

/// `used-tools`: calls per tool over `sessions` (newest first), and the
/// `listed_tools` setting of the `top` most called.
pub(crate) fn used_tools_report(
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

pub(crate) fn cmd_env(rest: &[String]) -> Result<(), String> {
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

pub(crate) fn cmd_projects(rest: &[String]) -> Result<(), String> {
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
