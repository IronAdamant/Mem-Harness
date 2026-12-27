use crate::{doctor_checks, natives, parse_optional_host_flag, prepare, OPTIONAL_PHASE5_BACKENDS};
use mh_core::{project, Config, HostKind, HostProfile};
use mh_json::Value;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

pub(crate) fn cmd_doctor(rest: &[String]) -> ExitCode {
    let (host_flag, json) = match parse_optional_host_flag(rest, true) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mem-harness doctor: {e}");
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
    let profile = cfg.host_profile(host_flag);
    let wrapped_sandbox = HostKind::wrapped_sandbox_tier();
    let mut ok = true;
    let mut missing_bins: Vec<String> = Vec::new();
    if !json {
        println!("project: {}", root.display());
        println!("ok   host      {}", profile.kind.as_str());
        if let Some(ref tier) = wrapped_sandbox {
            if tier.eq_ignore_ascii_case("wrapped") {
                println!("ok   sandbox   wrapped via Legatus");
            } else {
                println!("ok   sandbox   wrapped ({tier}) via Legatus");
            }
        }
        println!("ok   config: {}", cfg.source);
        if !root.join(".git").exists() {
            println!("warn project: no .git here; Chisel, Probatio and Trammel's ref checks need a git repository");
        }
    }
    for b in &cfg.backends {
        let optional = OPTIONAL_PHASE5_BACKENDS.contains(&b.name.as_str());
        match project::find_command(&b.command, &root) {
            Some(p) => {
                if !json {
                    println!("ok   {:<9} {}", b.name, p.display());
                }
            }
            None if optional => {
                if !json {
                    println!("info {:<9} optional Phase 5 backend `{}` not installed (skipped gracefully)", b.name, b.command);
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
        let optional_cli = OPTIONAL_PHASE5_BACKENDS.contains(&cli.as_str());
        if !optional_cli && project::find_command(&cli, &root).is_none() {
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
    let spec_lock = mh_hooks::protect::spec_lock_summary(&root);
    if spec_lock.configured && spec_lock.damaged {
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
        if spec_lock.configured {
            if spec_lock.damaged {
                println!(
                    "FAIL spec_lock Spec-Lock ERROR (damaged): {}",
                    spec_lock
                        .error
                        .as_deref()
                        .unwrap_or("corrupt `.sigillum/spec-lock.manifest`")
                );
            } else {
                println!(
                    "ok   spec_lock {} locked path(s) in `.sigillum/spec-lock.manifest`",
                    spec_lock.locked_count
                );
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
            } else if r.effective_health() == mh_core::HealthState::Error
                && !mh_core::contract::is_unsupported_env_error(&r.summary)
            {
                "FAIL"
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
    let ro = read_only_of_for_host(&cfg, &profile, &root, &lists, &probatio_rt);
    let short_lines = short_list_lines_for_host(&cfg, &profile, &root, &lists, &ro);
    for (name, res) in &lists {
        if let Err(e) = res {
            let optional = OPTIONAL_PHASE5_BACKENDS.contains(&name.as_str())
                && e.to_ascii_lowercase().contains("not found");
            if !optional {
                ok = false;
                if !json {
                    println!("FAIL server    {name}: {e}");
                }
            }
        }
    }
    let ledger = doctor_checks::build_doctor_ledger(&cfg, &root, &readiness, &lists, &shadows);
    // C1-CB-3: `ok` MUST be `false` (exit 1) whenever ANY backend or check
    // reports `ToolStatus::Fail` (including `HealthState::Error` readiness).
    if ledger
        .iter()
        .any(|e| e.status == mh_core::contract::ToolStatus::Fail)
    {
        ok = false;
    }
    // C1-E2E-11: warn clearly when a user config shadows built-in harness.json
    // and omits installed built-in backends.
    let omitted_builtins = doctor_checks::find_omitted_builtin_backends(&cfg, &root);
    let omitted_warn = (!omitted_builtins.is_empty()).then(|| {
        format!(
            "warn config    {} shadows built-in harness.json and omits {} installed built-in backend(s): {}; update or remove the user config to enable them",
            cfg.source,
            omitted_builtins.len(),
            omitted_builtins.join(", ")
        )
    });
    let matcher_warn = match profile.kind {
        HostKind::Claude => {
            doctor_checks::check_claude_pre_tool_matcher(project::home().as_deref())
        }
        HostKind::Agy => doctor_checks::check_agy_pre_tool_matcher(project::home().as_deref()),
        HostKind::Generic => None,
    };
    if json {
        let mut warnings: Vec<Value> = Vec::new();
        if let Some(ref w) = omitted_warn {
            warnings.push(Value::str(w.clone()));
        }
        if let Some(ref w) = matcher_warn {
            warnings.push(Value::str(w.clone()));
        }
        let mut spec_lock_val = Value::obj(vec![
            ("configured", Value::Bool(spec_lock.configured)),
            ("locked_count", Value::int(spec_lock.locked_count as i64)),
            ("damaged", Value::Bool(spec_lock.damaged)),
        ]);
        if let Some(ref err) = spec_lock.error {
            spec_lock_val.set("error", Value::str(err.clone()));
        }
        let mut out = Value::obj(vec![
            ("project", Value::str(root.display().to_string())),
            ("host_profile", Value::str(profile.kind.as_str())),
            ("config", Value::str(cfg.source.clone())),
            ("ok", Value::Bool(ok)),
            ("spec_lock", spec_lock_val),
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
            (
                "omitted_builtin_backends",
                Value::Array(omitted_builtins.into_iter().map(Value::str).collect()),
            ),
            ("warnings", Value::Array(warnings)),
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
        if let Some(ref tier) = wrapped_sandbox {
            out.set(
                "sandbox",
                Value::obj(vec![
                    ("wrapped", Value::Bool(true)),
                    ("isolation_tier", Value::str(tier.clone())),
                ]),
            );
        }
        println!("{}", out.to_json());
    } else {
        if let Some(ref w) = omitted_warn {
            println!("{w}");
        }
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
pub(crate) const NOT_OLD_STORES: &[&str] = &[".swarmwork", ".probatio", ".wikifier_staging"];

/// Libellus feeds spend from 1.5.0 (`spend --stdin`); an older one is
/// skipped by the stop hooks, said once here.
pub(crate) const SPEND_SINCE: (u64, u64, u64) = (1, 5, 0);

pub(crate) fn spend_feed_warning(r: &mh_hooks::ready::Readiness) -> Option<String> {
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
pub(crate) fn list_backends(
    cfg: &Config,
    root: &Path,
) -> Vec<(String, Result<Vec<Value>, String>)> {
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

pub(crate) fn pairs_of(lists: &[(String, Result<Vec<Value>, String>)]) -> Vec<(&str, &[Value])> {
    lists
        .iter()
        .map(|(n, r)| (n.as_str(), r.as_deref().unwrap_or(&[])))
        .collect()
}

#[cfg(test)]
pub(crate) fn read_only_of(
    cfg: &Config,
    root: &Path,
    lists: &[(String, Result<Vec<Value>, String>)],
) -> mh_proxy::ReadOnly {
    read_only_of_for_host(
        cfg,
        &HostProfile::for_host(HostKind::Claude, true),
        root,
        lists,
        &[],
    )
}

pub(crate) fn read_only_of_for_host(
    cfg: &Config,
    profile: &HostProfile,
    root: &Path,
    lists: &[(String, Result<Vec<Value>, String>)],
    probatio_rt: &[(String, String)],
) -> mh_proxy::ReadOnly {
    mh_proxy::read_only_for_host(
        cfg,
        profile,
        &natives(Some(root), cfg),
        &pairs_of(lists),
        probatio_rt,
    )
}

#[cfg(test)]
pub(crate) fn short_list_lines(
    cfg: &Config,
    root: &Path,
    lists: &[(String, Result<Vec<Value>, String>)],
    ro: &mh_proxy::ReadOnly,
) -> Vec<String> {
    short_list_lines_for_host(
        cfg,
        &HostProfile::for_host(HostKind::Claude, true),
        root,
        lists,
        ro,
    )
}

/// `doctor`'s lines on the short list (`listed_tools`): how many tools it
/// lists of how many are on, each entry that matches nothing, and the
/// read-only tools it keeps out of a reviewer's allow-list. None without
/// a short list.
pub(crate) fn short_list_lines_for_host(
    cfg: &Config,
    profile: &HostProfile,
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
    let v = mh_proxy::listing_for_host(
        cfg,
        profile,
        &natives(Some(root), cfg),
        &pairs_of(lists),
        &down,
    );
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
pub(crate) fn read_only_text_for(ro: &mh_proxy::ReadOnly, profile: &HostProfile) -> Vec<String> {
    let mut out = vec![
        ro.allow_line_for(profile),
        format!(
            "# Read-only ({}): paste the line above into an agent definition for a reviewer that seeds no faults.",
            profile.kind.as_str()
        ),
    ];
    if !ro.seeded.is_empty() {
        out.push(ro.reviewer_line_for(profile));
        out.push("# A lane reviewer that seeds faults (Probatio): the line above, which adds these tools. They are not read-only; each writes only Probatio's cache and its own out folder in the worktree:".to_string());
        for (n, w) in &ro.seeded {
            out.push(format!("#   {n}: {w}"));
        }
    }
    out
}

#[cfg(test)]
pub(crate) fn read_only_text(ro: &mh_proxy::ReadOnly) -> Vec<String> {
    read_only_text_for(ro, &HostProfile::for_host(HostKind::Claude, false))
}
