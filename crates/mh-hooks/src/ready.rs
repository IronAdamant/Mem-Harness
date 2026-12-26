//! Readiness: can each backend answer for this project? (contract C1)
//!
//! "Up" only says a server process answered `initialize`; an empty index
//! answers too. So each backend's `ready` command (`<cli> ready --json`,
//! from its `ready` setting) is run in the project, with the environment
//! and store setting its server gets, all at once and each under its own
//! short time limit. It prints one line of JSON: `ready`, `state`,
//! `summary`, `fix`. A tool too old to have the command, or one that
//! cannot tell, is `unknown`, with the version to upgrade to: never a guess.
//!
//! `harness_status`, `mem-harness doctor` and the brief all call [`check`].

use crate::run::{run_command_env, CmdOut, Env};
use mh_core::{BackendSpec, Config, HealthState};
use mh_json::Value;
use std::path::Path;
use std::time::Duration;

/// The states of contract C1, plus `indexing`, `constitution_tampered`, and `unknown`.
pub const STATES: &[&str] = &[
    "ready",
    "ready_empty",
    "unindexed",
    "empty",
    "missing",
    "stale",
    "building",
    "indexing",
    "failed",
    "error",
    "damaged",
    "constitution_tampered",
    "unknown",
];

/// Longest `summary` or `fix` kept from a tool's answer (`harness_status`
/// shows it whole; the brief shows at most [`crate::start::BRIEF_TEXT`]).
const MAX_TEXT: usize = 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct Readiness {
    pub backend: String,
    /// The program run (the tool's CLI), empty without a `ready` setting.
    pub cli: String,
    /// `None`: unknown (no command, too old, or it could not tell).
    pub ready: Option<bool>,
    /// One of [`STATES`].
    pub state: String,
    pub summary: String,
    /// The one call or command that makes it ready, as the tool gave it.
    pub fix: Option<String>,
    /// The tool's version, when its answer gave one.
    pub version: Option<String>,
    /// How many commits the tool's map/index is behind HEAD, when reported.
    pub behind_commits: Option<i64>,
    /// ISO-8601 UTC timestamp when the map/index was last analysed, when reported.
    pub analysed_at: Option<String>,
    /// Probatio 0.14+: reviewer tools reported by `probatio ready --json`
    /// as `(tool_own_name, writes_description)`.
    pub reviewer_tools: Vec<(String, String)>,
    /// Hub 1.8+: disabled tool groups reported by `coordinationhub ready --json`
    /// under `tools.groups_off` as `(group_name, enable_hint)`.
    pub groups_off: Vec<(String, String)>,
    /// Honest 5-state operational health (`UNINDEXED | INDEXING | READY_EMPTY | READY | ERROR`).
    pub health: Option<HealthState>,
}

impl Readiness {
    fn unknown(backend: &str, cli: &str, summary: String) -> Readiness {
        Readiness {
            backend: backend.to_string(),
            cli: cli.to_string(),
            ready: None,
            state: "unknown".into(),
            summary,
            fix: None,
            version: None,
            behind_commits: None,
            analysed_at: None,
            reviewer_tools: Vec::new(),
            groups_off: Vec::new(),
            health: None,
        }
    }

    /// Returns `true` when this readiness entry indicates the backend CLI is not installed.
    pub fn is_not_installed(&self) -> bool {
        let low = self.summary.to_ascii_lowercase();
        self.ready.is_none() && (low.contains("not installed") || low.contains("not found"))
    }

    /// Honest 5-state health derived from the backend's explicit `health` field
    /// when reported, or mapped cleanly from legacy `(ready, state, summary)`.
    pub fn effective_health(&self) -> HealthState {
        if let Some(h) = self.health {
            return h;
        }
        match self.state.as_str() {
            "building" | "indexing" => HealthState::Indexing,
            "failed" | "damaged" | "constitution_tampered" => HealthState::Error,
            "missing" | "empty" => {
                if self.ready == Some(true) {
                    HealthState::ReadyEmpty
                } else {
                    HealthState::Unindexed
                }
            }
            "stale" => {
                if self.ready == Some(false) {
                    HealthState::Unindexed
                } else {
                    HealthState::Ready
                }
            }
            "ready" => {
                let low = self.summary.to_ascii_lowercase();
                if low.contains("0 documents")
                    || low.contains("0 files")
                    || low.contains("no store yet")
                {
                    HealthState::ReadyEmpty
                } else {
                    HealthState::Ready
                }
            }
            _ => match self.ready {
                Some(true) => HealthState::Ready,
                Some(false) => HealthState::Unindexed,
                None => {
                    let low = self.summary.to_ascii_lowercase();
                    if low.contains("timed out")
                        || low.contains("panicked")
                        || low.contains("exited")
                    {
                        HealthState::Error
                    } else {
                        HealthState::Unindexed
                    }
                }
            },
        }
    }

    pub fn to_value(&self) -> Value {
        let opt = |s: &Option<String>| s.clone().map(Value::str).unwrap_or(Value::Null);
        let mut v = Value::obj(vec![
            ("ready", self.ready.map(Value::Bool).unwrap_or(Value::Null)),
            ("state", Value::str(self.state.clone())),
            ("health", Value::str(self.effective_health().as_str())),
            ("summary", Value::str(self.summary.clone())),
            ("fix", opt(&self.fix)),
            ("version", opt(&self.version)),
        ]);
        if let Some(n) = self.behind_commits {
            v.set("behind_commits", Value::int(n));
        }
        if let Some(at) = &self.analysed_at {
            v.set("analysed_at", Value::str(at.clone()));
        }
        v
    }

    /// True when the map/index is behind HEAD and does NOT say its next read refreshes it.
    pub fn behind_without_refresh(&self) -> bool {
        if self.state == "stale" {
            return true;
        }
        let low = self.summary.to_ascii_lowercase();
        let behind = self.behind_commits.is_some_and(|n| n > 0)
            || (self.fix.is_some() && (low.contains("behind") || low.contains("stale")));
        behind && (self.fix.is_some() || !crate::start::self_refreshes(&self.summary))
    }

    /// One line: `stele: not ready (empty): 0 documents indexed; fix: stele_index ...`.
    pub fn line(&self) -> String {
        let head = match self.ready {
            Some(true) if self.state == "stale" => "behind (stale)".to_string(),
            Some(true) if self.behind_without_refresh() => "behind".to_string(),
            // Ready with no set-up step, but say so when the store is not
            // there yet (the first write makes it): C1 ruling.
            Some(true) if self.state != "ready" => format!("ready ({})", self.state),
            Some(true) => "ready".to_string(),
            Some(false) => format!("not ready ({})", self.state),
            None => "unknown".to_string(),
        };
        let mut out = format!("{}: {head}", self.backend);
        // An unknown summary already starts "unknown: ...".
        let summary = match self.ready {
            None => self
                .summary
                .strip_prefix("unknown: ")
                .unwrap_or(&self.summary),
            _ => &self.summary,
        };
        if !summary.is_empty() {
            out.push_str(&format!(": {summary}"));
        }
        if let Some(f) = &self.fix {
            out.push_str(&format!("; fix: {f}"));
        }
        out
    }
}

/// Runs a program: (program, args, working directory, time limit, extra
/// environment). [`check`] uses the real one; tests pass their own.
pub type Runner<'a> = dyn Fn(&str, &[&str], &Path, Duration, &[(String, String)]) -> Result<CmdOut, String>
    + Sync
    + 'a;

/// Every backend's readiness, in config order, run concurrently.
pub fn check(cfg: &Config, root: &Path) -> Vec<Readiness> {
    check_with(cfg, root, &run_command_env)
}

/// [`check`] with another runner.
pub fn check_with(cfg: &Config, root: &Path, run: &Runner<'_>) -> Vec<Readiness> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = cfg
            .backends
            .iter()
            .map(|b| scope.spawn(move || check_one(cfg, b, root, run)))
            .collect();
        handles
            .into_iter()
            .zip(&cfg.backends)
            .map(|(h, b)| {
                h.join().unwrap_or_else(|_| {
                    Readiness::unknown(&b.name, "", "the readiness check panicked".into())
                })
            })
            .collect()
    })
}

/// The command a backend's readiness is asked with, and its extra
/// environment: the server's (store, disable list, `MEM_HARNESS`, tool
/// prefix), and its store flag when the store is passed as one.
pub fn command_for(cfg: &Config, b: &BackendSpec, root: &Path) -> Option<(Vec<String>, Env)> {
    let spec = b.ready.as_ref()?;
    let (_, env) = cfg.launch(b, root);
    let mut argv = spec.command.clone();
    if let (Some(st), Some(dir)) = (&b.storage, cfg.storage_dir(&b.name, root)) {
        if !st.arg.is_empty() {
            argv.push(st.arg.clone());
            argv.push(dir.to_string_lossy().into_owned());
        }
    }
    Some((argv, env))
}

fn check_one(cfg: &Config, b: &BackendSpec, root: &Path, run: &Runner<'_>) -> Readiness {
    let Some(spec) = &b.ready else {
        return Readiness::unknown(
            &b.name,
            "",
            "unknown: no ready command is configured for it (backends[].ready)".into(),
        );
    };
    let Some((argv, env)) = command_for(cfg, b, root) else {
        return Readiness::unknown(&b.name, "", "unknown: no ready command".into());
    };
    let limit = Duration::from_secs(spec.timeout_s);
    // An older tool may take `ready` for something else (Trammel 4.5 runs
    // it as a goal), so ask its version first and skip one that is older.
    if let Some(since) = parse_version(&spec.since) {
        if let Ok(out) = run(&argv[0], &["--version"], root, limit, &env) {
            if let Some(v) = version_of(&out).filter(|v| *v < since) {
                let mut r = Readiness::unknown(&b.name, &argv[0], upgrade(&b.name, &spec.since));
                r.version = Some(format!("{}.{}.{}", v.0, v.1, v.2));
                return r;
            }
        }
    }
    let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
    let allow_home =
        mh_core::project::allow_home_root_env() && mh_core::project::is_refused_root(root);
    let res = if allow_home && !args.contains(&"--allow-home-root") {
        let mut with_flag = args.clone();
        with_flag.push("--allow-home-root");
        let first = run(&argv[0], &with_flag, root, limit, &env);
        let rejected_flag = first.as_ref().is_ok_and(|o| {
            o.code != Some(0) && {
                let err = o.stderr.to_ascii_lowercase();
                err.contains("unknown")
                    || err.contains("unexpected")
                    || err.contains("unrecognized")
                    || err.contains("invalid")
            }
        });
        if rejected_flag {
            run(&argv[0], &args, root, limit, &env)
        } else {
            first
        }
    } else {
        run(&argv[0], &args, root, limit, &env)
    };
    parse(&b.name, &argv[0], &spec.since, res)
}

/// A tool's text on one line: whole up to [`MAX_TEXT`] characters, else
/// cut at a sentence or clause end, else left out; never inside a word.
fn clean(s: &str) -> String {
    let flat: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    match mh_core::text::fit(&flat, MAX_TEXT) {
        mh_core::text::Fit::Whole(t) => t,
        mh_core::text::Fit::Cut(t) => format!("{t} (cut)"),
        mh_core::text::Fit::Out => "(too long to show)".to_string(),
    }
}

/// A tool's version from its `--version` output: the string `version` of
/// the whole stdout when it is one JSON object (Trammel prints
/// `{"schema_version":"4.0.0","version":"4.6.0"}`, Probatio pretty JSON
/// with a `schemaVersion` first), else the first `x.y.z` on a line.
pub fn version_of(out: &CmdOut) -> Option<(u64, u64, u64)> {
    if let Ok(v) = mh_json::parse(out.stdout.trim()) {
        if let Some(s) = v.get("version").and_then(Value::as_str) {
            return parse_version(s);
        }
    }
    out.stdout
        .lines()
        .chain(out.stderr.lines())
        .find_map(parse_version)
}

/// The first `x.y.z` (or `x.y`) in a line, as numbers.
pub fn parse_version(line: &str) -> Option<(u64, u64, u64)> {
    line.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter(|t| t.contains('.'))
        .find_map(|t| {
            let mut parts = t.split('.').filter(|p| !p.is_empty());
            let a = parts.next()?.parse().ok()?;
            let b = parts.next()?.parse().ok()?;
            let c = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
            Some((a, b, c))
        })
}

fn upgrade(backend: &str, since: &str) -> String {
    if since.is_empty() {
        format!("unknown: upgrade {backend} to a version with `ready --json`")
    } else {
        format!("unknown: upgrade {backend} to {since} or later")
    }
}

/// Read a `ready` command's result. Exit 0 with a JSON line holding a
/// boolean `ready` is an answer; anything else is `unknown`, and says why.
pub fn parse(backend: &str, cli: &str, since: &str, res: Result<CmdOut, String>) -> Readiness {
    let out = match res {
        Ok(o) => o,
        Err(e) if e.contains("not found") => {
            return Readiness::unknown(
                backend,
                cli,
                format!("unknown: {cli} is not installed ({e})"),
            )
        }
        Err(e) => return Readiness::unknown(backend, cli, format!("unknown: {}", clean(&e))),
    };
    let answer = out.stdout.lines().find_map(|l| {
        let v = mh_json::parse(l.trim()).ok()?;
        v.get("ready")?.as_bool()?;
        Some(v)
    });
    let Some(v) = answer else {
        let why = out
            .stderr
            .lines()
            .chain(out.stdout.lines())
            .map(str::trim)
            .find(|l| !l.is_empty())
            .map(clean)
            .unwrap_or_default();
        let why_low = why.to_ascii_lowercase();
        let looks_too_old = why_low.contains("unrecognized subcommand")
            || why_low.contains("unknown subcommand")
            || why_low.contains("unknown command")
            || why_low.contains("unexpected argument")
            || why_low.contains("found argument")
            || (why.is_empty() && out.code == Some(2));
        if !looks_too_old && out.code != Some(0) && !why.is_empty() {
            return Readiness {
                backend: backend.to_string(),
                cli: cli.to_string(),
                ready: Some(false),
                state: "failed".to_string(),
                summary: format!(
                    "ready check failed (`{cli} ready --json` exited {}): {why}",
                    out.code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "on a signal".into())
                ),
                fix: None,
                behind_commits: None,
                analysed_at: None,
                reviewer_tools: Vec::new(),
                groups_off: Vec::new(),
                health: Some(HealthState::Error),
                version: None,
            };
        }
        let mut summary = upgrade(backend, since);
        if out.code != Some(0) || !why.is_empty() {
            summary.push_str(&format!(
                " (`{cli} ready --json` exited {}{}{})",
                out.code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "on a signal".into()),
                if why.is_empty() { "" } else { ": " },
                why
            ));
        }
        return Readiness::unknown(backend, cli, summary);
    };
    let ready = v.get("ready").and_then(Value::as_bool);
    let state = v
        .get("state")
        .and_then(Value::as_str)
        .filter(|s| STATES.contains(s))
        .map(str::to_string)
        .unwrap_or_else(|| {
            if ready == Some(true) {
                "ready"
            } else {
                "unknown"
            }
            .to_string()
        });
    let text = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(clean)
            .filter(|s| !s.is_empty())
    };
    let behind_commits = v.get("behind_commits").and_then(Value::as_i64);
    let analysed_at = text("analysed_at");
    let reviewer_tools = v
        .get("reviewer_tools")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let tool = item.get("tool")?.as_str()?.trim();
                    let writes = item
                        .get("writes")
                        .and_then(Value::as_str)
                        .map(clean)
                        .unwrap_or_default();
                    (!tool.is_empty()).then(|| (tool.to_string(), writes))
                })
                .collect()
        })
        .unwrap_or_default();
    let groups_off = v
        .get("tools")
        .and_then(|t| t.get("groups_off"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let group = item.get("group")?.as_str()?.trim();
                    let enable = item
                        .get("enable")
                        .and_then(Value::as_str)
                        .map(clean)
                        .unwrap_or_default();
                    (!group.is_empty()).then(|| (group.to_string(), enable))
                })
                .collect()
        })
        .unwrap_or_default();
    let health = v
        .get("health")
        .and_then(Value::as_str)
        .and_then(HealthState::parse);
    Readiness {
        backend: backend.to_string(),
        cli: cli.to_string(),
        ready,
        state,
        summary: text("summary").unwrap_or_default(),
        fix: text("fix"),
        version: text("version"),
        behind_commits,
        analysed_at,
        reviewer_tools,
        groups_off,
        health,
    }
}

/// `{"<backend>": {ready, state, summary, fix, version}, ...}` in order.
pub fn to_json(list: &[Readiness]) -> Value {
    let mut v = Value::obj(vec![]);
    for r in list {
        v.set(&r.backend, r.to_value());
    }
    v
}

#[cfg(test)]
mod version_tests {
    use super::*;

    /// The suite tools' real `--version` outputs (round 3 builds).
    #[test]
    fn versions_are_read_from_json_before_the_first_number() {
        let out = |s: &str| CmdOut {
            code: Some(0),
            stdout: s.into(),
            stderr: String::new(),
        };
        for (text, want) in [
            ("stele-context 2.6.0\n", (2, 6, 0)),
            ("wikifier 5.7.0", (5, 7, 0)),
            ("chisel 0.26.0", (0, 26, 0)),
            ("coordinationhub 1.4.0", (1, 4, 0)),
            ("relatum 1.5.0", (1, 5, 0)),
            (r#"{"name":"libellus","version":"1.5.0"}"#, (1, 5, 0)),
            (r#"{"name":"adsertio","version":"1.6.0"}"#, (1, 6, 0)),
            (
                r#"{"name":"trammel","ok":true,"schema_version":"4.0.0","version":"4.6.0"}"#,
                (4, 6, 0),
            ),
            (
                "{\n  \"name\": \"probatio\",\n  \"schemaVersion\": 2,\n  \"schema\": \"1.2.0\",\n  \"version\": \"0.10.0\"\n}\n",
                (0, 10, 0),
            ),
            // Probatio 0.12: the version is the envelope's summary.
            (
                "{\n  \"schemaVersion\": 2,\n  \"ok\": true,\n  \"command\": \"version\",\n  \"summary\": \"0.12.0\",\n  \"next\": \"This is the Probatio binary.\",\n  \"nextCall\": null\n}\n",
                (0, 12, 0),
            ),
            ("chisel 0.27.0", (0, 27, 0)),
            ("wikifier 5.9.0", (5, 9, 0)),
            (r#"{"name":"libellus","version":"1.9.0"}"#, (1, 9, 0)),
            ("mnema 0.1.0\n", (0, 1, 0)),
            ("atlas 0.1.0\n", (0, 1, 0)),
            ("praxis 0.1.0\n", (0, 1, 0)),
        ] {
            assert_eq!(version_of(&out(text)), Some(want), "{text}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    fn out(code: i32, stdout: &str, stderr: &str) -> Result<CmdOut, String> {
        Ok(CmdOut {
            code: Some(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        })
    }

    #[test]
    fn answers_are_read_and_old_tools_are_unknown() {
        let r = parse(
            "stele",
            "stele-context",
            "2.6.0",
            out(
                0,
                "{\"tool\":\"stele\",\"version\":\"2.6.0\",\"ready\":false,\"state\":\"empty\",\"summary\":\"0 documents indexed\",\"fix\":\"stele_index paths=[\\\"crates\\\"]\"}\n",
                "",
            ),
        );
        assert_eq!(r.ready, Some(false));
        assert_eq!(r.state, "empty");
        assert_eq!(r.fix.as_deref(), Some("stele_index paths=[\"crates\"]"));
        assert!(r
            .line()
            .starts_with("stele: not ready (empty): 0 documents"));
        // Today's tools have no `ready`: unknown, with the version to get.
        let old = parse(
            "stele",
            "stele-context",
            "2.6.0",
            out(2, "", "error: unknown command 'ready'\n"),
        );
        assert_eq!(old.ready, None);
        assert_eq!(old.state, "unknown");
        assert!(
            old.summary
                .starts_with("unknown: upgrade stele to 2.6.0 or later"),
            "{}",
            old.summary
        );
        assert!(old.summary.contains("unknown command"));
        let missing = parse(
            "chisel",
            "chisel",
            "0.25.0",
            Err("chisel not found on PATH".into()),
        );
        assert!(missing.summary.contains("not installed"));
        let slow = parse(
            "chisel",
            "chisel",
            "0.25.0",
            Err("chisel timed out after 5s".into()),
        );
        assert_eq!(slow.ready, None);
        // A state outside the contract is not passed on as one.
        let odd = parse(
            "hub",
            "coordinationhub",
            "",
            out(0, "{\"ready\":true,\"state\":\"great\"}", ""),
        );
        assert_eq!((odd.ready, odd.state.as_str()), (Some(true), "ready"));
        // A long summary is kept whole (the brief shortens its own copy);
        // one past the limit is cut at a sentence end, never in a word.
        let long = format!("{}. {}", "word ".repeat(100).trim(), "tail ".repeat(200));
        let r = parse(
            "stele",
            "stele-context",
            "",
            out(
                0,
                &format!(
                    "{{\"ready\":true,\"summary\":\"{}\"}}",
                    "word ".repeat(150).trim()
                ),
                "",
            ),
        );
        assert_eq!(r.summary, "word ".repeat(150).trim());
        assert_eq!(
            clean(&long),
            format!("{}. (cut)", "word ".repeat(100).trim())
        );
        assert_eq!(clean(&"x".repeat(1200)), "(too long to show)");
        // Ready, but the store is made by the first write: the state shows.
        let lazy = parse(
            "libellus",
            "libellus",
            "1.5.0",
            out(0, "{\"ready\":true,\"state\":\"missing\",\"summary\":\"no store yet; the first note creates it\",\"fix\":null}", ""),
        );
        assert_eq!(lazy.fix, None);
        assert_eq!(
            lazy.line(),
            "libellus: ready (missing): no store yet; the first note creates it"
        );
        // Praxis constitution_tampered is preserved honestly (never collapsed to unknown).
        let tampered = parse(
            "praxis",
            "praxis",
            "0.1.0",
            out(
                0,
                "{\"ready\":false,\"state\":\"constitution_tampered\",\"summary\":\"constitution digest mismatch\",\"fix\":\"praxis doctor --json\"}",
                "",
            ),
        );
        assert_eq!(tampered.ready, Some(false));
        assert_eq!(tampered.state, "constitution_tampered");
        assert!(tampered
            .line()
            .starts_with("praxis: not ready (constitution_tampered):"));
    }

    /// An older tool is never sent `ready` (Trammel 4.5 would run it as a
    /// goal): its version is asked first, and it is unknown with the
    /// version to upgrade to.
    #[test]
    fn a_tool_older_than_ready_is_not_asked() {
        let cfg = Config::builtin();
        let root = PathBuf::from("/tmp/p");
        let asked_ready = Mutex::new(Vec::new());
        let run = |p: &str, a: &[&str], _: &Path, _: Duration, _: &[(String, String)]| {
            if a == ["--version"] {
                return out(0, &format!("{p} 4.5.1\n"), "");
            }
            asked_ready.lock().unwrap().push(p.to_string());
            out(0, "{\"ready\":true}", "")
        };
        let list = check_with(&cfg, &root, &run);
        let trammel = list.iter().find(|r| r.backend == "trammel").unwrap();
        assert_eq!(trammel.ready, None);
        assert_eq!(
            trammel.summary,
            "unknown: upgrade trammel to 4.6.0 or later"
        );
        assert_eq!(trammel.version.as_deref(), Some("4.5.1"));
        assert_eq!(
            trammel.line(),
            "trammel: unknown: upgrade trammel to 4.6.0 or later"
        );
        let asked = asked_ready.lock().unwrap();
        assert!(!asked.iter().any(|p| p == "trammel"), "{asked:?}");
        // 4.5.1 is newer than chisel's 0.25.0 and stele's 2.6.0: those are asked.
        assert!(asked.iter().any(|p| p == "chisel"));
        assert_eq!(parse_version("libellus 1.4.1"), Some((1, 4, 1)));
        assert_eq!(parse_version("v2.6"), Some((2, 6, 0)));
        assert_eq!(parse_version("no version"), None);
    }

    #[test]
    fn every_backend_is_asked_at_once_with_its_servers_environment() {
        let cfg = Config::builtin();
        let root = PathBuf::from("/tmp/some-project");
        let seen: Mutex<Vec<(String, Vec<String>, Env)>> = Mutex::new(Vec::new());
        let run = |p: &str, a: &[&str], _: &Path, _: Duration, env: &[(String, String)]| {
            seen.lock().unwrap().push((
                p.to_string(),
                a.iter().map(|s| s.to_string()).collect(),
                env.to_vec(),
            ));
            // Long enough that running them one after another would show.
            std::thread::sleep(Duration::from_millis(200));
            out(
                0,
                "{\"ready\":true,\"state\":\"ready\",\"summary\":\"fine\"}",
                "",
            )
        };
        let t = std::time::Instant::now();
        let list = check_with(&cfg, &root, &run);
        assert!(
            t.elapsed() < Duration::from_millis(1500),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(list.len(), 19);
        assert!(list.iter().all(|r| r.ready == Some(true)));
        let seen = seen.lock().unwrap();
        let hub = seen
            .iter()
            .find(|(p, a, _)| p == "coordinationhub" && a[0] == "ready")
            .unwrap();
        assert_eq!(&hub.1[..2], ["ready", "--json"]);
        assert_eq!(hub.1[2], "--storage-dir");
        let stele = seen
            .iter()
            .find(|(p, a, _)| p == "stele-context" && a[0] == "ready")
            .unwrap();
        for k in [
            "STELE_CONTEXT_STORAGE_DIR",
            "STELE_DISABLE",
            "MEM_HARNESS",
            "MEM_HARNESS_TOOL_PREFIX",
        ] {
            assert!(stele.2.iter().any(|(ek, _)| ek == k), "{k}");
        }
        let atlas = seen
            .iter()
            .find(|(p, a, _)| p == "atlas" && a[0] == "ready")
            .unwrap();
        for k in [
            "ATLAS_DIR",
            "ATLAS_MEM_HARNESS_MODE",
            "MEM_HARNESS",
            "MEM_HARNESS_TOOL_PREFIX",
        ] {
            assert!(atlas.2.iter().any(|(ek, _)| ek == k), "{k}");
        }
        let praxis = seen
            .iter()
            .find(|(p, a, _)| p == "praxis" && a[0] == "ready")
            .unwrap();
        for k in ["PRAXIS_DIR", "MEM_HARNESS", "MEM_HARNESS_TOOL_PREFIX"] {
            assert!(praxis.2.iter().any(|(ek, _)| ek == k), "{k}");
        }
    }
}
