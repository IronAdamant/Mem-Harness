//! The MCP server Claude Code talks to. It fronts every backend (one MCP
//! server per suite tool) as one server, plus native `harness_*` tools.
//!
//! Protocol: MCP over stdio, newline-delimited JSON-RPC 2.0. Input is read
//! on the calling thread; every tool call runs on its own thread, so a slow
//! call never blocks another. All output goes through one mutex, one
//! message per line, flushed after each. No batches; lines whose content
//! (without the `\n` or `\r\n`) is over [`MAX_LINE`] bytes are answered
//! -32700 and skipped. Backends' `notifications/message` are relayed, so the
//! server declares `logging`; `logging/setLevel` filters what is relayed.
//!
//! A backend whose start or `tools/list` failed is fetched again: by a
//! timer with backoff, by a later `tools/list`, and by a call to a name
//! under its prefix; when its tools appear the client gets
//! `notifications/tools/list_changed`. Concurrent calls under one failed
//! backend share one start. A backend's `hide_tools` and
//! `only_tools` are applied here, whatever the backend itself honours.

mod assist;
mod catalog;
mod jobs;
mod seals;
mod server;
mod text;

use mh_backend::{Backend, BackendStatus, CallError, CancelToken, EventSink};
use mh_core::Config;
use mh_json::Value;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub use catalog::ReadOnly;
pub use server::{DEFAULT_PROTOCOL, MAX_LINE, PROTOCOL_VERSIONS};
pub use text::{instructions, INSTRUCTIONS_MAX};

/// The read-only subset (contract C4) of what these backends list, as the
/// proxy would expose it: for `mem-harness read-only-tools`, which lists
/// the backends without serving.
pub fn read_only(cfg: &Config, natives: &[NativeTool], backends: &[(&str, &[Value])]) -> ReadOnly {
    read_only_with_reviewer_tools(cfg, natives, backends, &[])
}

/// [`read_only`] with live `reviewer_tools` from `probatio ready --json`.
pub fn read_only_with_reviewer_tools(
    cfg: &Config,
    natives: &[NativeTool],
    backends: &[(&str, &[Value])],
    probatio_reviewer_tools: &[(String, String)],
) -> ReadOnly {
    let names: Vec<&str> = backends.iter().map(|(n, _)| *n).collect();
    catalog_of(cfg, natives, backends).read_only_with_reviewer_tools(
        cfg,
        &names,
        probatio_reviewer_tools,
    )
}

/// What the short list (`listed_tools`) makes of these backends' tools,
/// for `mem-harness doctor`: `{listed, on, listed_tools, unmatched}`, as
/// `harness_status` gives it. `down` names the backends that could not
/// list their tools, with why.
pub fn listing(
    cfg: &Config,
    natives: &[NativeTool],
    backends: &[(&str, &[Value])],
    down: &[(String, String)],
) -> Value {
    catalog_of(cfg, natives, backends).listing_value(cfg, down)
}

/// The catalog the server would build from these backends' tools.
fn catalog_of(
    cfg: &Config,
    natives: &[NativeTool],
    backends: &[(&str, &[Value])],
) -> catalog::Catalog {
    let mut defs = server::builtin_defs(cfg);
    defs.extend(
        natives
            .iter()
            .enumerate()
            .map(|(i, n)| (n.def.clone(), catalog::Target::Native(i))),
    );
    catalog::Catalog::build(cfg, &defs, backends).0
}

/// A tool the harness answers itself.
#[derive(Clone)]
pub struct NativeTool {
    /// The full MCP tool object: `name` (already `harness_*`),
    /// `description`, `inputSchema`.
    pub def: Value,
    /// Gets the call's `arguments` object; returns the MCP `result` object
    /// (`{content:[...]}`), or Err(text), which becomes an `isError` result.
    pub run: Arc<dyn Fn(Value) -> Result<Value, String> + Send + Sync>,
}

/// Serve MCP on `input`/`output` with one backend per `cfg.backends` entry
/// (built by `mh_backend::build`, run in `project`). Returns on input EOF
/// after shutting the backends down.
pub fn serve<R: BufRead, W: Write + Send + 'static>(
    cfg: Config,
    project: PathBuf,
    natives: Vec<NativeTool>,
    input: R,
    output: W,
) -> Result<(), String> {
    let plan: Vec<_> = cfg
        .backends
        .iter()
        .map(|spec| cfg.launch(spec, &project))
        .collect();
    let opts = Options {
        project: Some(project.clone()),
        data_dir: mh_core::inbox::harness_dir(&project),
        ..Options::default()
    };
    let make = move |sink: EventSink| {
        plan.into_iter()
            .map(
                |(spec, env)| match mh_backend::build(&spec, env, &project, sink.clone()) {
                    Ok(b) => b,
                    Err(e) => Arc::new(Broken {
                        name: spec.name.clone(),
                        error: e,
                    }) as Arc<dyn Backend>,
                },
            )
            .collect()
    };
    serve_with_options(cfg, natives, make, input, output, opts)
}

/// [`serve`] with the backends made by `make_backends`, which gets the sink
/// every backend reports its events to. For tests and other kinds of backend.
pub fn serve_with<R: BufRead, W: Write + Send + 'static>(
    cfg: Config,
    natives: Vec<NativeTool>,
    make_backends: impl FnOnce(EventSink) -> Vec<Arc<dyn Backend>>,
    input: R,
    output: W,
) -> Result<(), String> {
    serve_with_options(
        cfg,
        natives,
        make_backends,
        input,
        output,
        Options::default(),
    )
}

/// Knobs for [`serve_with_options`]; the default is what [`serve`] uses.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Options {
    /// Retry failed backends on a timer with backoff (default true). Off,
    /// only a `tools/list` or a call under a backend's prefix starts a
    /// failed backend again; tests use this to be deterministic.
    pub retry_timer: bool,
    /// The project root: readiness checks (`harness_status`) and
    /// `harness_lint_brief` run here, and the store tools' "call
    /// harness_init" hint checks its stores. `None`: readiness is unknown.
    pub project: Option<PathBuf>,
    /// The harness's own folder for the project
    /// (`mh_core::inbox::harness_dir`): the job inbox and the usage
    /// counts are written here. `None`: neither is written.
    pub data_dir: Option<PathBuf>,
    /// `waitSeconds` the job watcher passes to a backend's `job_status`.
    pub job_wait_s: u64,
    /// Least time between two `job_status` calls for one watched job when
    /// the backend answers at once (an older tool that does not wait).
    pub job_poll: Duration,
    /// How long a job is watched at most.
    pub job_max: Duration,
    /// How often the usage counts are saved while calls come in (they are
    /// always saved when the session ends).
    pub usage_every: Duration,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            retry_timer: true,
            project: None,
            data_dir: None,
            job_wait_s: 600,
            job_poll: Duration::from_secs(10),
            job_max: Duration::from_secs(6 * 3600),
            usage_every: Duration::from_secs(60),
        }
    }
}

/// [`serve_with`] with [`Options`].
pub fn serve_with_options<R: BufRead, W: Write + Send + 'static>(
    cfg: Config,
    natives: Vec<NativeTool>,
    make_backends: impl FnOnce(EventSink) -> Vec<Arc<dyn Backend>>,
    input: R,
    output: W,
    opts: Options,
) -> Result<(), String> {
    server::run(cfg, natives, make_backends, input, output, opts)
}

/// Stands in for a backend that could not even be built, so the failure
/// shows in `harness_status` and in every call instead of vanishing.
struct Broken {
    name: String,
    error: String,
}

impl Backend for Broken {
    fn name(&self) -> &str {
        &self.name
    }
    fn start(&self) -> Result<(), CallError> {
        Err(CallError::Unavailable(self.error.clone()))
    }
    fn status(&self) -> BackendStatus {
        BackendStatus {
            error: Some(self.error.clone()),
            ..BackendStatus::default()
        }
    }
    fn list_tools(&self) -> Result<Vec<Value>, CallError> {
        self.start().map(|_| Vec::new())
    }
    fn call_tool(
        &self,
        _: &str,
        _: Value,
        _: Option<Value>,
        _: &CancelToken,
    ) -> Result<Value, CallError> {
        self.start().map(|_| Value::Null)
    }
    fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_instructions_fit() {
        let text = instructions(&Config::builtin());
        assert!(text.len() <= INSTRUCTIONS_MAX, "{} bytes", text.len());
        assert!(text.contains("locks: hub"));
        assert!(text.contains("-> stele_find_references"));
        assert!(text.contains("compaction"));
        assert!(
            !text.contains("(more routes"),
            "built-in routes were cut:\n{text}"
        );
    }

    /// With a short list the instructions say in one sentence how to reach
    /// the tools that are not listed, and still fit.
    #[test]
    fn short_list_instructions_name_harness_call_and_fit() {
        let mut cfg = Config::builtin();
        assert!(!instructions(&cfg).contains("harness_call"));
        cfg.listed_tools = Some(vec!["vigil_*".into()]);
        let text = instructions(&cfg);
        assert!(text.len() <= INSTRUCTIONS_MAX, "{} bytes", text.len());
        assert!(
            text.contains("harness_call {tool, arguments} runs one not listed"),
            "{text}"
        );
        assert!(text.contains("locks: hub") && text.contains("-> stele_find_references"));
        assert!(text.ends_with("never rely on remembered ones."));
        // Routes to listed tools come first; the hidden ones after one line
        // that says how to reach them.
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s}:\n{text}"));
        let head = at(text::HIDDEN_ROUTES);
        assert!(at("-> vigil_stale") < head, "{text}");
        assert!(at("-> stele_find_references") > head, "{text}");
        assert_eq!(text.matches(text::HIDDEN_ROUTES).count(), 1);
        // Every route listed: no such line.
        cfg.listed_tools = Some(cfg.routes.iter().map(|r| r.tool.clone()).collect());
        assert!(!instructions(&cfg).contains(text::HIDDEN_ROUTES));
    }

    #[test]
    fn long_instructions_are_cut_at_a_line() {
        let mut cfg = Config::builtin();
        let r = cfg.routes[0].clone();
        for _ in 0..100 {
            cfg.routes.push(r.clone());
        }
        let text = instructions(&cfg);
        assert!(text.len() <= INSTRUCTIONS_MAX);
        assert!(text.contains("(more routes are in harness.json)"));
        assert!(text.ends_with("never rely on remembered ones."));
    }
}
