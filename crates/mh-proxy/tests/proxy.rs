//! Drives `serve_with` through an in-memory pipe with fake backends.

use mh_backend::{Backend, BackendEvent, BackendStatus, CallError, CancelToken, EventSink};
use mh_core::Config;
use mh_json::{parse, Value};
use mh_proxy::{serve_with_options, NativeTool, Options};
use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The longest any wait in these tests may take. Only a failing test
/// waits this long; a loaded machine (several builds at once) needs more
/// than 10 s to parse the two 64 MB lines of the MAX_LINE test.
const DEADLINE: Duration = Duration::from_secs(30);

// ---------- fake backend ----------

#[derive(Default)]
struct Fake {
    name: String,
    tools: Mutex<Vec<Value>>,
    fail_start: Option<String>,
    /// `start` fails this many more times, then succeeds.
    flaky_starts: AtomicU32,
    /// When set, `start` blocks until it is opened.
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    calls: Mutex<Vec<(String, Value, Option<Value>)>>,
    lists: AtomicU32,
    release: AtomicBool,
    saw_cancel: AtomicBool,
    shut: AtomicBool,
    /// `start` was entered (before the gate).
    entered: AtomicBool,
    /// `start` finished (past the gate).
    started: AtomicBool,
    /// `shutdown` ran after `start` finished.
    shut_after_start: AtomicBool,
    /// When set, a waiting `job_status` answers with this status.
    job_end: Mutex<Option<String>>,
    /// Fixed answers: (tool, text, isError).
    canned: Mutex<Vec<(String, String, bool)>>,
    /// Fixed answers by the call's `id` argument: (tool, id, text).
    by_id: Mutex<Vec<(String, String, String)>>,
    /// Milliseconds a `by_id` answer waits before it is given.
    by_id_delay: AtomicU32,
    /// Fixed whole results: (tool, result JSON).
    raw: Mutex<Vec<(String, String)>>,
    /// When set, an ended `job_status` answers with this result JSON
    /// (`{id}` and `{end}` filled in) instead of one JSON text block.
    job_raw: Mutex<Option<String>>,
    /// The version `status` reports (default `9.9`).
    version: Mutex<Option<String>>,
}

fn tool(name: &str) -> Value {
    parse(&format!(
        r#"{{"name":"{name}","description":"does {name}","inputSchema":{{"type":"object"}},"annotations":{{"x":1.50}}}}"#
    ))
    .unwrap()
}

impl Fake {
    fn new(name: &str, tools: &[&str]) -> Fake {
        Fake {
            name: name.into(),
            tools: Mutex::new(tools.iter().map(|t| tool(t)).collect()),
            ..Fake::default()
        }
    }
    fn wait_until(&self, what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + DEADLINE;
        while !f() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Backend for Fake {
    fn name(&self) -> &str {
        &self.name
    }
    fn start(&self) -> Result<(), CallError> {
        self.entered.store(true, Ordering::SeqCst);
        if let Some(g) = &self.gate {
            let mut open = g.0.lock().unwrap();
            while !*open {
                open = g.1.wait(open).unwrap();
            }
        }
        // `fetch_update` is deprecated on newer toolchains; `try_update` needs a
        // newer one than the 1.83 this builds with.
        #[allow(deprecated)]
        let flaky = self
            .flaky_starts
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if flaky {
            return Err(CallError::Timeout("no initialize reply within 30 s".into()));
        }
        self.started.store(true, Ordering::SeqCst);
        match &self.fail_start {
            Some(e) => Err(CallError::Unavailable(e.clone())),
            None => Ok(()),
        }
    }
    fn status(&self) -> BackendStatus {
        BackendStatus {
            up: self.fail_start.is_none(),
            error: self.fail_start.clone(),
            server_info: Some(
                parse(&format!(
                    r#"{{"name":"{}-server","version":"{}"}}"#,
                    self.name,
                    self.version.lock().unwrap().clone().unwrap_or("9.9".into())
                ))
                .unwrap(),
            ),
            instructions: None,
            starts: 1,
        }
    }
    fn list_tools(&self) -> Result<Vec<Value>, CallError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        Ok(self.tools.lock().unwrap().clone())
    }
    fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        meta: Option<Value>,
        cancel: &CancelToken,
    ) -> Result<Value, CallError> {
        self.calls
            .lock()
            .unwrap()
            .push((tool.to_string(), arguments.clone(), meta.clone()));
        let text = |t: String| {
            Ok(Value::obj(vec![(
                "content",
                Value::Array(vec![Value::obj(vec![
                    ("type", Value::str("text")),
                    ("text", Value::str(t)),
                ])]),
            )]))
        };
        let id = arguments.get("id").and_then(Value::as_str).unwrap_or("");
        let keyed = self
            .by_id
            .lock()
            .unwrap()
            .iter()
            .find(|(t, i, _)| t == tool && i == id)
            .map(|(_, _, x)| x.clone());
        if let Some(x) = keyed {
            let ms = self.by_id_delay.load(Ordering::SeqCst);
            thread::sleep(Duration::from_millis(u64::from(ms)));
            return text(x);
        }
        let canned = self
            .canned
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _, _)| t == tool)
            .cloned();
        let raw = self
            .raw
            .lock()
            .unwrap()
            .iter()
            .find(|(t, _)| t == tool)
            .map(|(_, r)| r.clone());
        if let Some(r) = raw {
            return Ok(parse(&r).unwrap());
        }
        if let Some((_, t, err)) = canned {
            return Ok(Value::obj(vec![
                (
                    "content",
                    Value::Array(vec![Value::obj(vec![
                        ("type", Value::str("text")),
                        ("text", Value::str(t)),
                    ])]),
                ),
                ("isError", Value::Bool(err)),
            ]));
        }
        match tool {
            "block" => loop {
                if cancel.is_cancelled() {
                    self.saw_cancel.store(true, Ordering::SeqCst);
                    return Err(CallError::Cancelled);
                }
                if self.shut.load(Ordering::SeqCst) {
                    return Err(CallError::Unavailable("shut down".into()));
                }
                thread::sleep(Duration::from_millis(1));
            },
            "slow" => loop {
                if self.release.load(Ordering::SeqCst) {
                    return text("slow done".into());
                }
                if self.shut.load(Ordering::SeqCst) {
                    return Err(CallError::Unavailable("shut down".into()));
                }
                thread::sleep(Duration::from_millis(1));
            },
            "rpc_fail" => Err(CallError::Rpc {
                code: -32001,
                message: "bad input".into(),
                data: Some(parse(r#"{"field":"n"}"#).unwrap()),
            }),
            "down" => Err(CallError::Unavailable(
                "its process crashed; reinstall it".into(),
            )),
            "late" => Err(CallError::Timeout("no reply in 600 s".into())),
            "panic" => panic!("bug in backend"),
            // A long call answered early with a job (contract C6).
            "start_long" => {
                text(r#"{"job_id":"j1","status":"running","summary":"started"}"#.into())
            }
            "job_status" => {
                let id = arguments
                    .get("job_id")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let peek = arguments.get("waitSeconds").and_then(Value::as_i64) == Some(0);
                loop {
                    if let Some(end) = self.job_end.lock().unwrap().clone() {
                        if let Some(r) = self.job_raw.lock().unwrap().clone() {
                            let r = r.replace("{id}", &id).replace("{end}", &end);
                            return Ok(parse(&r).unwrap());
                        }
                        return text(format!(
                            r#"{{"job_id":"{id}","status":"{end}","summary":"5 survivors"}}"#
                        ));
                    }
                    if peek {
                        return text(format!(r#"{{"job_id":"{id}","status":"running"}}"#));
                    }
                    if cancel.is_cancelled() {
                        return Err(CallError::Cancelled);
                    }
                    if self.shut.load(Ordering::SeqCst) {
                        return Err(CallError::Unavailable("shut down".into()));
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            }
            "cancel_job" => text(r#"{"status":"cancelled"}"#.into()),
            // Answers with its arguments as the payload.
            "echo_job" => text(arguments.to_json()),
            t if t.ends_with("err_result") => Ok(Value::obj(vec![
                (
                    "content",
                    Value::Array(vec![Value::obj(vec![
                        ("type", Value::str("text")),
                        ("text", Value::str("no store here")),
                    ])]),
                ),
                ("isError", Value::Bool(true)),
            ])),
            _ => {
                let meta = meta.unwrap_or(Value::Null);
                text(format!(
                    r#"{{"tool":"{tool}","args":{arguments},"meta":{meta}}}"#
                ))
            }
        }
    }
    fn shutdown(&self) {
        self.shut.store(true, Ordering::SeqCst);
        if self.started.load(Ordering::SeqCst) {
            self.shut_after_start.store(true, Ordering::SeqCst);
        }
    }
}

// ---------- in-memory pipe ----------

struct ChanReader {
    rx: Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
}

impl Read for ChanReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.buf.is_empty() {
            match self.rx.recv() {
                Ok(bytes) => self.buf.extend(bytes),
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len());
        for (slot, b) in out.iter_mut().zip(self.buf.drain(..n)) {
            *slot = b;
        }
        Ok(n)
    }
}

#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Harness {
    tx: Option<Sender<Vec<u8>>>,
    out: SharedBuf,
    sink: Arc<Mutex<Option<EventSink>>>,
    join: Option<JoinHandle<Result<(), String>>>,
}

const CONFIG: &str = r#"{
  "version": 1,
  "backends": [
    { "name": "alpha", "command": "alpha-mcp", "disable_env": "ALPHA_DISABLE", "disable": [{"what": "extras", "why": "noise"}] },
    { "name": "relatum", "command": "relatum-mcp", "strip_prefix": "relatum_" },
    { "name": "beta", "command": "beta-mcp", "disable_env": "BETA_DISABLE" }
  ],
  "ownership": [
    { "feature": "locks", "owner": "alpha", "why": "one lock table", "disable": { "beta": ["take_lock"] } },
    { "feature": "rules", "owner": "relatum", "why": "notes only" }
  ],
  "routes": [ { "question": "who holds a file", "tool": "alpha_take_lock" } ]
}"#;

fn cfg() -> Config {
    Config::from_json(CONFIG, "test.json").unwrap()
}

fn start(natives: Vec<NativeTool>, backends: Vec<Arc<Fake>>) -> Harness {
    start_cfg(cfg(), natives, backends)
}

fn start_cfg(cfg: Config, natives: Vec<NativeTool>, backends: Vec<Arc<Fake>>) -> Harness {
    start_opts(cfg, natives, backends, Options::default())
}

/// No retry timer: only a list or a call starts a failed backend again.
fn no_timer() -> Options {
    let mut o = Options::default();
    o.retry_timer = false;
    o
}

fn start_opts(
    cfg: Config,
    natives: Vec<NativeTool>,
    backends: Vec<Arc<Fake>>,
    opts: Options,
) -> Harness {
    let backends = backends
        .into_iter()
        .map(|b| b as Arc<dyn Backend>)
        .collect();
    start_dyn(cfg, natives, backends, vec![], opts)
}

/// Start with any backends; each of `sinks` gets the event sink too.
fn start_dyn(
    cfg: Config,
    natives: Vec<NativeTool>,
    backends: Vec<Arc<dyn Backend>>,
    sinks: Vec<Arc<Mutex<Option<EventSink>>>>,
    opts: Options,
) -> Harness {
    let (tx, rx) = channel();
    let out = SharedBuf::default();
    let sink = Arc::new(Mutex::new(None));
    let (o, s) = (out.clone(), sink.clone());
    let join = thread::spawn(move || {
        let input = BufReader::new(ChanReader {
            rx,
            buf: VecDeque::new(),
        });
        serve_with_options(
            cfg,
            natives,
            move |es: EventSink| {
                *s.lock().unwrap() = Some(es.clone());
                for x in sinks {
                    *x.lock().unwrap() = Some(es.clone());
                }
                backends
            },
            input,
            o,
            opts,
        )
    });
    Harness {
        tx: Some(tx),
        out,
        sink,
        join: Some(join),
    }
}

impl Harness {
    fn send(&self, line: &str) {
        self.tx
            .as_ref()
            .unwrap()
            .send(format!("{line}\n").into_bytes())
            .unwrap();
    }
    fn raw_lines(&self) -> Vec<String> {
        let bytes = self.out.0.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        assert!(
            text.is_empty() || text.ends_with('\n'),
            "partial line in output"
        );
        text.lines().map(str::to_string).collect()
    }
    fn lines(&self) -> Vec<Value> {
        self.raw_lines()
            .iter()
            .map(|l| parse(l).unwrap_or_else(|e| panic!("bad output line {l}: {e}")))
            .collect()
    }
    fn wait(&self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + DEADLINE;
        loop {
            if let Some(v) = self.lines().into_iter().find(&f) {
                return v;
            }
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}; output: {:?}",
                self.raw_lines()
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn reply(&self, id: &str) -> Value {
        self.wait(&format!("reply {id}"), |v| {
            v.get("id").map(Value::to_json).as_deref() == Some(id)
        })
    }
    fn request(&self, id: i64, method: &str, params: &str) -> Value {
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#
        ));
        self.reply(&id.to_string())
    }
    fn init(&self) {
        self.request(0, "initialize", r#"{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}"#);
        self.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    }
    fn tool_names(&self, id: i64) -> Vec<String> {
        let r = self.request(id, "tools/list", "{}");
        r.get("result")
            .unwrap()
            .get("tools")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.get("name").unwrap().as_str().unwrap().to_string())
            .collect()
    }
    fn emit(&self, backend: &str, ev: BackendEvent) {
        let sink = self.sink.lock().unwrap().clone().unwrap();
        sink(backend, ev);
    }
    /// Close the input, wait for `serve_with` to return, give back the output.
    fn finish(mut self) -> Vec<Value> {
        self.tx = None;
        let r = self.join.take().unwrap().join().unwrap();
        assert_eq!(r, Ok(()));
        self.lines()
    }
}

fn text_of(reply: &Value) -> String {
    reply
        .get("result")
        .unwrap()
        .get("content")
        .unwrap()
        .as_array()
        .unwrap()[0]
        .get("text")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

fn is_error(reply: &Value) -> bool {
    reply
        .get("result")
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn three() -> (Arc<Fake>, Arc<Fake>, Arc<Fake>) {
    (
        Arc::new(Fake::new(
            "alpha",
            &[
                "echo",
                "block",
                "slow",
                "rpc_fail",
                "down",
                "late",
                "take_lock",
            ],
        )),
        Arc::new(Fake::new("relatum", &["relatum_get", "get", "relatum_new"])),
        Arc::new(Fake::new("beta", &["echo"])),
    )
}

fn native(
    name: &str,
    f: impl Fn(Value) -> Result<Value, String> + Send + Sync + 'static,
) -> NativeTool {
    NativeTool {
        def: parse(&format!(
            r#"{{"name":"{name}","description":"native","inputSchema":{{"type":"object"}}}}"#
        ))
        .unwrap(),
        run: Arc::new(f),
    }
}

// ---------- tests ----------

#[test]
fn initialize_negotiates_the_version() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a, r, b]);
    let v = h.request(1, "initialize", r#"{"protocolVersion":"2024-11-05"}"#);
    let res = v.get("result").unwrap();
    assert_eq!(
        res.get("protocolVersion").unwrap().as_str(),
        Some("2024-11-05")
    );
    assert_eq!(
        res.get("serverInfo").unwrap().get("name").unwrap().as_str(),
        Some("mem-harness")
    );
    assert_eq!(
        res.get("capabilities").unwrap().to_json(),
        r#"{"tools":{"listChanged":true},"logging":{}}"#
    );
    let ins = res.get("instructions").unwrap().as_str().unwrap();
    assert!(
        ins.contains("locks: alpha") && ins.contains("who holds a file -> alpha_take_lock"),
        "{ins}"
    );
    assert!(ins.contains("compaction"));

    // Unknown, and 2025-03-26 (it needs batches, which are not taken):
    // the newest supported.
    for (id, asked) in [(2, "1999-01-01"), (5, "2025-03-26")] {
        let v = h.request(
            id,
            "initialize",
            &format!(r#"{{"protocolVersion":"{asked}"}}"#),
        );
        assert_eq!(
            v.get("result")
                .unwrap()
                .get("protocolVersion")
                .unwrap()
                .as_str(),
            Some(mh_proxy::PROTOCOL_VERSIONS[0]),
            "{asked}"
        );
    }
    assert_eq!(mh_proxy::PROTOCOL_VERSIONS[0], "2025-11-25");
    assert!(!mh_proxy::PROTOCOL_VERSIONS.contains(&"2025-03-26"));
    let v = h.request(3, "initialize", r#"{"protocolVersion":"2025-11-25"}"#);
    assert_eq!(
        v.get("result")
            .unwrap()
            .get("protocolVersion")
            .unwrap()
            .as_str(),
        Some("2025-11-25")
    );
    assert_eq!(
        h.request(4, "ping", "{}").get("result").unwrap().to_json(),
        "{}"
    );
    // The initialized notification gets no reply.
    h.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    let out = h.finish();
    assert_eq!(out.len(), 5, "{out:?}");
}

#[test]
fn builtin_config_instructions_fit() {
    let h = start_cfg(Config::builtin(), vec![], vec![]);
    let v = h.request(1, "initialize", "{}");
    let ins = v
        .get("result")
        .unwrap()
        .get("instructions")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    let max = mh_proxy::INSTRUCTIONS_MAX;
    assert!(ins.len() <= max, "{} bytes", ins.len());
    assert!(ins.contains("task-board: libellus"));
    assert!(ins.contains("cross-project-semantic-memory: mnema"));
    assert!(ins.contains("macro-architecture-graph: atlas"));
    assert!(ins.contains("rsi-lesson-lifecycle: praxis"));
    assert!(
        ins.contains("which tests do I need to run for what I just changed -> chisel_diff_impact")
    );
    // The agents' own words reach the instructions, and nothing was cut.
    for phrase in [
        "seeded faults: would a test fail if this line were wrong -> probatio_mutate_diff",
        "take nothing on its word",
        "who breaks if I change this file -> wikifier_get_dependents",
        "what is waiting, running, blocked on what -> libellus_board",
        "check the commit before a push or merge, keep the receipt -> trammel_verify_step",
        "hand back so it survives a restart -> hub_hand_back",
        "which agent has gone quiet -> hub_list_agents",
        "-> mnema_recall",
        "-> atlas_query_subgraph",
        "-> praxis_select",
        "several agents share one working tree; with a worktree each, skip them",
        "harness_ask",
    ] {
        assert!(ins.contains(phrase), "{phrase}:\n{ins}");
    }
    assert!(!ins.contains("(more routes"), "{ins}");
    assert!(!ins.contains("call harness_init once"));
    h.finish();
}

#[test]
fn tools_list_merges_and_prefixes() {
    let (a, r, b) = three();
    let natives = vec![
        native("harness_hello", |_| Ok(Value::obj(vec![]))),
        native("alpha_echo", |_| Ok(Value::obj(vec![]))),
    ];
    let h = start(natives, vec![a, r, b]);
    h.init();
    let v = h.request(1, "tools/list", r#"{"cursor":null}"#);
    let tools = v
        .get("result")
        .unwrap()
        .get("tools")
        .unwrap()
        .as_array()
        .unwrap()
        .clone();
    let names: Vec<&str> = tools
        .iter()
        .map(|t| t.get("name").unwrap().as_str().unwrap())
        .collect();
    // Built-ins first (no templates in this config, so no harness_template):
    // status, ask, lint_brief, 4 composite facades, then custom natives.
    assert_eq!(
        &names[..9],
        &[
            "harness_status",
            "harness_ask",
            "harness_lint_brief",
            "harness_code_impact",
            "harness_verify_diff",
            "harness_remember",
            "harness_recall",
            "harness_hello",
            "alpha_echo"
        ]
    );
    // The native alpha_echo won; alpha's echo is not listed twice.
    assert_eq!(names.iter().filter(|n| **n == "alpha_echo").count(), 1);
    assert_eq!(
        tools[8].get("description").unwrap().as_str(),
        Some("native")
    );
    assert!(names.contains(&"alpha_take_lock"));
    assert!(names.contains(&"beta_echo"));
    // strip_prefix: relatum_get stays relatum_get; bare `get` collides with it and loses.
    assert!(names.contains(&"relatum_get") && names.contains(&"relatum_new"));
    assert_eq!(names.iter().filter(|n| **n == "relatum_get").count(), 1);
    assert!(!names.iter().any(|n| n.contains("relatum_relatum")));
    // Everything but the name is kept, numbers byte for byte.
    let t = tools
        .iter()
        .find(|t| t.get("name").unwrap().as_str() == Some("beta_echo"))
        .unwrap();
    assert_eq!(
        t.to_json(),
        r#"{"name":"beta_echo","description":"does echo","inputSchema":{"type":"object"},"annotations":{"x":1.50}}"#
    );
    h.finish();
}

#[test]
fn calls_route_and_pass_arguments_and_meta_through() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a.clone(), r.clone(), b.clone()]);
    h.init();
    h.tool_names(1);
    h.send(r#"{"jsonrpc":"2.0","id":"s-1","method":"tools/call","params":{"name":"alpha_echo","arguments":{"n":1.50,"big":12345678901234567890},"_meta":{"progressToken":7}}}"#);
    let v = h.reply(r#""s-1""#);
    assert_eq!(
        text_of(&v),
        r#"{"tool":"echo","args":{"n":1.50,"big":12345678901234567890},"meta":{"progressToken":7}}"#
    );
    let v = h.request(2, "tools/call", r#"{"name":"relatum_get"}"#);
    assert_eq!(
        text_of(&v),
        r#"{"tool":"relatum_get","args":{},"meta":null}"#
    );
    let v = h.request(3, "tools/call", r#"{"name":"beta_echo","arguments":{}}"#);
    assert!(text_of(&v).contains(r#""tool":"echo""#));
    assert_eq!(a.calls.lock().unwrap().len(), 1);
    assert_eq!(r.calls.lock().unwrap()[0].0, "relatum_get");
    assert_eq!(b.calls.lock().unwrap().len(), 1);
    h.finish();
}

#[test]
fn backend_errors_map_to_rpc_errors_or_error_results() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a, r, b]);
    h.init();
    h.tool_names(1);
    let v = h.request(
        2,
        "tools/call",
        r#"{"name":"alpha_rpc_fail","arguments":{}}"#,
    );
    assert_eq!(
        v.get("error").unwrap().to_json(),
        r#"{"code":-32001,"message":"bad input","data":{"field":"n"}}"#
    );
    let v = h.request(3, "tools/call", r#"{"name":"alpha_down"}"#);
    assert!(is_error(&v));
    let t = text_of(&v);
    assert!(
        t.contains("\"alpha\"") && t.contains("crashed") && t.contains("Fix"),
        "{t}"
    );
    let v = h.request(4, "tools/call", r#"{"name":"alpha_late"}"#);
    assert!(is_error(&v));
    assert!(text_of(&v).contains("did not answer in time"));
    h.finish();
}

#[test]
fn native_tools_run_and_report_errors() {
    let natives = vec![
        native("harness_ok", |args| {
            Ok(Value::obj(vec![
                ("content", Value::Array(vec![])),
                ("got", args),
            ]))
        }),
        native("harness_bad", |_| Err("no store here; run init".into())),
    ];
    let h = start(natives, vec![]);
    h.init();
    let v = h.request(
        1,
        "tools/call",
        r#"{"name":"harness_ok","arguments":{"a":[1]}}"#,
    );
    assert_eq!(
        v.get("result").unwrap().to_json(),
        r#"{"content":[],"got":{"a":[1]}}"#
    );
    let v = h.request(2, "tools/call", r#"{"name":"harness_bad"}"#);
    assert!(is_error(&v));
    assert_eq!(text_of(&v), "no store here; run init");
    h.finish();
}

#[test]
fn cancelled_call_gets_no_reply() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a.clone(), r, b]);
    h.init();
    h.tool_names(1);
    h.send(r#"{"jsonrpc":"2.0","id":"c-7","method":"tools/call","params":{"name":"alpha_block"}}"#);
    a.wait_until("the call to arrive", || !a.calls.lock().unwrap().is_empty());
    h.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"c-7","reason":"user"}}"#);
    a.wait_until("the cancel", || a.saw_cancel.load(Ordering::SeqCst));
    h.request(2, "ping", "{}");
    let out = h.finish();
    assert!(
        !out.iter()
            .any(|v| v.get("id").map(Value::to_json).as_deref() == Some(r#""c-7""#)),
        "{out:?}"
    );
}

#[test]
fn slow_call_does_not_block_a_fast_one() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a.clone(), r, b]);
    h.init();
    h.tool_names(1);
    h.send(r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"alpha_slow"}}"#);
    a.wait_until("the slow call", || !a.calls.lock().unwrap().is_empty());
    let fast = h.request(11, "tools/call", r#"{"name":"alpha_echo"}"#);
    assert!(text_of(&fast).contains("echo"));
    assert!(!h
        .lines()
        .iter()
        .any(|v| v.get("id").map(Value::to_json).as_deref() == Some("10")));
    a.release.store(true, Ordering::SeqCst);
    let slow = h.reply("10");
    assert_eq!(text_of(&slow), "slow done");
    let out = h.finish();
    let pos = |id: &str| {
        out.iter()
            .position(|v| v.get("id").map(Value::to_json).as_deref() == Some(id))
            .unwrap()
    };
    assert!(pos("11") < pos("10"));
}

#[test]
fn tools_changed_sends_list_changed_once_per_real_change() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a, r, b.clone()]);
    h.init();
    assert!(!h.tool_names(1).contains(&"beta_fresh".to_string()));
    let lists = b.lists.load(Ordering::SeqCst);
    // Unchanged list: refetched, nothing sent.
    h.emit("beta", BackendEvent::ToolsChanged);
    b.wait_until("the refetch", || b.lists.load(Ordering::SeqCst) > lists);
    b.tools.lock().unwrap().push(tool("fresh"));
    h.emit("beta", BackendEvent::ToolsChanged);
    let is_changed = |v: &Value| {
        v.get("method").and_then(Value::as_str) == Some("notifications/tools/list_changed")
    };
    h.wait("list_changed", is_changed);
    assert!(h.tool_names(2).contains(&"beta_fresh".to_string()));
    // An exit keeps the tools (the next call restarts it): no change.
    h.emit("beta", BackendEvent::Exited("killed by signal 9".into()));
    let st = h.request(
        3,
        "tools/call",
        r#"{"name":"harness_status","arguments":{"verbose":true}}"#,
    );
    assert!(text_of(&st).contains("killed by signal 9"));
    let out = h.finish();
    assert_eq!(out.iter().filter(|v| is_changed(v)).count(), 1, "{out:?}");
}

#[test]
fn relay_is_passed_through_unchanged() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a, r, b]);
    h.init();
    let msg = r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":7,"progress":0.50,"total":1}}"#;
    h.emit("alpha", BackendEvent::Relay(parse(msg).unwrap()));
    h.wait("relay", |v| {
        v.get("method").and_then(Value::as_str) == Some("notifications/progress")
    });
    assert!(h.raw_lines().iter().any(|l| l == msg));
    h.finish();
}

#[test]
fn unknown_tools_and_methods_and_bad_input() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a, r, b]);
    h.init();
    h.tool_names(1);
    let v = h.request(2, "tools/call", r#"{"name":"gamma_take_lock"}"#);
    let e = v.get("error").unwrap();
    assert_eq!(e.get("code").unwrap().as_i64(), Some(-32602));
    let m = e.get("message").unwrap().as_str().unwrap();
    assert!(
        m.contains("gamma_take_lock") && m.contains("alpha_take_lock"),
        "{m}"
    );
    // Hidden by the ownership table: says who owns it.
    let v = h.request(3, "tools/call", r#"{"name":"beta_take_lock"}"#);
    let m = v
        .get("error")
        .unwrap()
        .get("message")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        m.contains("alpha_take_lock") && m.contains("owned by alpha"),
        "{m}"
    );

    let v = h.request(4, "resources/list", "{}");
    assert_eq!(
        v.get("error").unwrap().get("code").unwrap().as_i64(),
        Some(-32601)
    );
    h.send(r#"{"jsonrpc":"2.0","method":"notifications/whatever"}"#);

    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"#);
    let v = h.wait("parse error", |v| {
        v.get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_i64)
            == Some(-32700)
    });
    // The id is found in the broken text, so request 5 is answered.
    assert_eq!(v.get("id").unwrap().to_json(), "5");
    h.send(r#"[{"jsonrpc":"2.0","id":6,"method":"ping"}]"#);
    let v = h.wait("batch error", |v| {
        v.get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_i64)
            == Some(-32600)
    });
    assert!(v.get("id").unwrap().is_null());
    h.request(7, "ping", "{}");
    let out = h.finish();
    // init, list, 2 unknown tools, unknown method, parse, batch, ping.
    assert_eq!(out.len(), 8, "{out:?}");
}

#[test]
fn failed_backend_shows_in_status_and_its_tools_are_absent() {
    let (a, r, _) = three();
    let beta = Arc::new(Fake {
        fail_start: Some("beta-mcp not found on PATH; install it".into()),
        ..Fake::new("beta", &["echo"])
    });
    let h = start(vec![], vec![a, r, beta]);
    h.init();
    let names = h.tool_names(1);
    assert!(!names.iter().any(|n| n.starts_with("beta_")), "{names:?}");
    let v = h.request(
        2,
        "tools/call",
        r#"{"name":"harness_status","arguments":{"verbose":true}}"#,
    );
    let st = parse(&text_of(&v)).unwrap();
    assert_eq!(st.get("config").unwrap().as_str(), Some("test.json"));
    let backends = st.get("backends").unwrap().as_array().unwrap();
    let beta = backends
        .iter()
        .find(|b| b.get("name").unwrap().as_str() == Some("beta"))
        .unwrap();
    assert_eq!(beta.get("state").unwrap().as_str(), Some("failed"));
    assert!(beta
        .get("error")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("not found on PATH"));
    assert_eq!(beta.get("tools").unwrap().as_i64(), Some(0));
    assert_eq!(beta.get("disabled").unwrap().to_json(), r#"["take_lock"]"#);
    let alpha = &backends[0];
    assert_eq!(alpha.get("state").unwrap().as_str(), Some("up"));
    assert_eq!(alpha.get("tools").unwrap().as_i64(), Some(7));
    assert_eq!(
        alpha.get("server").unwrap().to_json(),
        r#"{"name":"alpha-server","version":"9.9"}"#
    );
    assert_eq!(alpha.get("disabled").unwrap().to_json(), r#"["extras"]"#);
    assert_eq!(alpha.get("starts").unwrap().as_i64(), Some(1));
    let own = st.get("ownership").unwrap().as_array().unwrap();
    assert_eq!(
        own[0].to_json(),
        r#"{"feature":"locks","owner":"alpha","why":"one lock table"}"#
    );
    // Calling one of its tools says why.
    let v = h.request(3, "tools/call", r#"{"name":"beta_echo"}"#);
    let m = v
        .get("error")
        .unwrap()
        .get("message")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        m.contains("backend \"beta\" failed") && m.contains("not found on PATH"),
        "{m}"
    );
    h.finish();
}

#[test]
fn first_list_waits_for_a_slow_start_without_blocking_input() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let slow = Arc::new(Fake {
        gate: Some(gate.clone()),
        ..Fake::new("beta", &["echo"])
    });
    let (a, r, _) = three();
    let h = start(vec![], vec![a, r, slow]);
    h.init();
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
    // Other requests are answered while the list waits.
    h.request(2, "ping", "{}");
    let st = h.request(
        3,
        "tools/call",
        r#"{"name":"harness_status","arguments":{"verbose":true}}"#,
    );
    assert!(text_of(&st).contains(r#""state":"starting""#));
    assert!(!h
        .lines()
        .iter()
        .any(|v| v.get("id").map(Value::to_json).as_deref() == Some("1")));
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
    let v = h.reply("1");
    let names = v.get("result").unwrap().get("tools").unwrap().to_json();
    assert!(names.contains("beta_echo") && names.contains("alpha_echo"));
    let out = h.finish();
    // The backend settled before the client saw a list: no list_changed.
    assert!(!out.iter().any(|v| v.get("method").is_some()), "{out:?}");
}

/// A backend still starting when input ends is stopped once its start
/// finishes, so no server outlives the harness.
#[test]
fn a_backend_that_finishes_starting_during_shutdown_is_stopped() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let slow = Arc::new(Fake {
        gate: Some(gate.clone()),
        ..Fake::new("beta", &["echo"])
    });
    let (a, r, _) = three();
    let h = start(vec![], vec![a, r, slow.clone()]);
    h.init();
    // The startup fetch must be inside `start` (past its closing check)
    // before input ends; otherwise it rightly never starts at all.
    slow.wait_until("start entered", || slow.entered.load(Ordering::SeqCst));
    let opener = {
        let gate = gate.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            *gate.0.lock().unwrap() = true;
            gate.1.notify_all();
        })
    };
    h.finish();
    opener.join().unwrap();
    assert!(slow.started.load(Ordering::SeqCst));
    assert!(
        slow.shut_after_start.load(Ordering::SeqCst),
        "the backend started after shutdown and was never stopped"
    );
}

#[test]
fn eof_shuts_backends_down() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a.clone(), r.clone(), b.clone()]);
    h.init();
    h.tool_names(1);
    // A call still running at EOF fails when its backend shuts down.
    h.send(r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"alpha_slow"}}"#);
    a.wait_until("the slow call", || !a.calls.lock().unwrap().is_empty());
    let out = h.finish();
    assert!(
        a.shut.load(Ordering::SeqCst)
            && r.shut.load(Ordering::SeqCst)
            && b.shut.load(Ordering::SeqCst)
    );
    let v = out
        .iter()
        .find(|v| v.get("id").map(Value::to_json).as_deref() == Some("9"))
        .expect("reply to 9");
    assert!(is_error(v));
}

// ---------- regressions from the adversarial review ----------

fn is_list_changed(v: &Value) -> bool {
    v.get("method").and_then(Value::as_str) == Some("notifications/tools/list_changed")
}

fn status_of(h: &Harness, id: i64, backend: &str) -> Value {
    let v = h.request(
        id,
        "tools/call",
        r#"{"name":"harness_status","arguments":{"verbose":true}}"#,
    );
    let st = parse(&text_of(&v)).unwrap();
    st.get("backends")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b.get("name").unwrap().as_str() == Some(backend))
        .unwrap()
        .clone()
}

/// A backend whose first start fails is fetched again by a call under its
/// prefix: the call is routed and the client hears list_changed. No retry
/// timer, so only the call can have brought it back.
#[test]
fn failed_first_start_is_retried_by_a_call() {
    let (a, r, _) = three();
    let beta = Arc::new(Fake::new("beta", &["echo"]));
    beta.flaky_starts.store(1, Ordering::SeqCst);
    let h = start_opts(cfg(), vec![], vec![a, r, beta.clone()], no_timer());
    h.init();
    assert!(!h.tool_names(1).contains(&"beta_echo".to_string()));
    let v = h.request(2, "tools/call", r#"{"name":"beta_echo"}"#);
    assert!(text_of(&v).contains(r#""tool":"echo""#), "{}", v.to_json());
    h.wait("list_changed", is_list_changed);
    assert!(h.tool_names(3).contains(&"beta_echo".to_string()));
    assert_eq!(
        status_of(&h, 4, "beta").get("state").unwrap().as_str(),
        Some("up")
    );
    h.finish();
}

/// Without any call, the retry timer brings the backend back.
#[test]
fn failed_first_start_is_retried_by_the_timer() {
    let (a, r, _) = three();
    let beta = Arc::new(Fake::new("beta", &["echo"]));
    beta.flaky_starts.store(1, Ordering::SeqCst);
    let h = start(vec![], vec![a, r, beta.clone()]);
    h.init();
    assert!(!h.tool_names(1).contains(&"beta_echo".to_string()));
    h.wait("list_changed", is_list_changed);
    assert!(h.tool_names(2).contains(&"beta_echo".to_string()));
    let out = h.finish();
    assert_eq!(out.iter().filter(|v| is_list_changed(v)).count(), 1);
}

/// A call under a backend that keeps failing tries it again, exactly once,
/// and says why. No retry timer, so every start is counted.
#[test]
fn call_under_a_failing_backend_reports_its_error() {
    let (a, r, _) = three();
    let beta = Arc::new(Fake::new("beta", &["echo"]));
    beta.flaky_starts.store(1000, Ordering::SeqCst);
    let h = start_opts(cfg(), vec![], vec![a, r, beta.clone()], no_timer());
    h.init();
    h.tool_names(1);
    let before = beta.flaky_starts.load(Ordering::SeqCst);
    let v = h.request(2, "tools/call", r#"{"name":"beta_echo"}"#);
    let e = v.get("error").unwrap();
    assert_eq!(e.get("code").unwrap().as_i64(), Some(-32602));
    let m = e.get("message").unwrap().as_str().unwrap();
    assert!(
        m.contains("backend \"beta\" failed") && m.contains("no initialize reply"),
        "{m}"
    );
    assert_eq!(
        before - beta.flaky_starts.load(Ordering::SeqCst),
        1,
        "the call should start the backend exactly once"
    );
    h.finish();
}

/// A panic in a backend's call_tool is an isError result, and the proxy
/// keeps serving.
#[test]
fn backend_panic_is_an_error_result() {
    let (_, r, b) = three();
    let alpha = Arc::new(Fake::new("alpha", &["panic", "echo"]));
    let h = start(vec![], vec![alpha, r, b]);
    h.init();
    h.tool_names(1);
    let v = h.request(42, "tools/call", r#"{"name":"alpha_panic"}"#);
    assert!(is_error(&v), "{}", v.to_json());
    let t = text_of(&v);
    assert!(
        t.contains("panicked") && t.contains("bug in backend"),
        "{t}"
    );
    let v = h.request(43, "tools/call", r#"{"name":"alpha_echo"}"#);
    assert!(text_of(&v).contains("echo"));
    h.finish();
}

/// `hide_tools` hides a backend's tool in the proxy: not listed, and a call
/// gets the unknown-tool error. A disabled tool the backend still lists is
/// flagged in harness_status.
#[test]
fn hide_tools_hides_and_ignored_disable_is_flagged() {
    let text = CONFIG.replace(
        r#""command": "beta-mcp","#,
        r#""command": "beta-mcp", "hide_tools": ["sec*"],"#,
    );
    let cfg = Config::from_json(&text, "test.json").unwrap();
    let (a, r, _) = three();
    let beta = Arc::new(Fake::new(
        "beta",
        &["echo", "take_lock", "secret", "second"],
    ));
    let h = start_cfg(cfg, vec![], vec![a, r, beta.clone()]);
    h.init();
    let names = h.tool_names(1);
    assert!(names.contains(&"beta_echo".to_string()), "{names:?}");
    assert!(
        !names.iter().any(|n| n.starts_with("beta_sec")),
        "{names:?}"
    );
    let v = h.request(2, "tools/call", r#"{"name":"beta_secret"}"#);
    let e = v.get("error").unwrap();
    assert_eq!(e.get("code").unwrap().as_i64(), Some(-32602));
    let m = e.get("message").unwrap().as_str().unwrap();
    assert!(m.starts_with("unknown tool \"beta_secret\""), "{m}");
    assert!(beta.calls.lock().unwrap().is_empty());
    let st = status_of(&h, 3, "beta");
    assert_eq!(st.get("hidden").unwrap().as_i64(), Some(2));
    assert_eq!(st.get("tools").unwrap().as_i64(), Some(2));
    assert_eq!(
        st.get("ignored_disable").unwrap().to_json(),
        r#"["take_lock"]"#
    );
    let alpha = status_of(&h, 4, "alpha");
    assert_eq!(alpha.get("ignored_disable").unwrap().to_json(), "[]");
    assert_eq!(alpha.get("hidden").unwrap().as_i64(), Some(0));
    h.finish();
}

/// `only_tools` matches the backend's own name, before the prefix is stripped.
#[test]
fn only_tools_matches_the_own_name() {
    let text = CONFIG.replace(
        r#""strip_prefix": "relatum_""#,
        r#""strip_prefix": "relatum_", "only_tools": ["relatum_g*"]"#,
    );
    let cfg = Config::from_json(&text, "test.json").unwrap();
    let (a, r, b) = three();
    let h = start_cfg(cfg, vec![], vec![a, r, b]);
    h.init();
    let names = h.tool_names(1);
    let rel: Vec<&String> = names.iter().filter(|n| n.starts_with("relatum_")).collect();
    assert_eq!(rel, ["relatum_get"], "{names:?}");
    h.finish();
}

/// An id without method, result or error is an invalid request; a response
/// (result or error) is ignored.
#[test]
fn request_without_method_is_rejected() {
    let h = start(vec![], vec![]);
    h.init();
    h.send(r#"{"jsonrpc":"2.0","id":5,"params":{}}"#);
    let v = h.reply("5");
    assert_eq!(
        v.get("error").unwrap().get("code").unwrap().as_i64(),
        Some(-32600)
    );
    h.send(r#"{"jsonrpc":"2.0","id":7,"result":{}}"#);
    h.send(r#"{"jsonrpc":"2.0","id":8,"error":{"code":1,"message":"x"}}"#);
    h.request(6, "ping", "{}");
    let out = h.finish();
    // initialize, the -32600, the ping.
    assert_eq!(out.len(), 3, "{out:?}");
}

/// Ids of every legal shape come back verbatim.
#[test]
fn ids_are_verbatim() {
    let h = start(vec![], vec![]);
    for id in [
        r#""x\"y""#,
        "12345678901234567890",
        "1.0",
        "-0",
        "1e3",
        "null",
    ] {
        h.send(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#));
        h.reply(id);
    }
    h.finish();
}

/// We never issue cursors, so any cursor is invalid.
#[test]
fn bogus_cursor_is_rejected() {
    let h = start(vec![], vec![]);
    h.init();
    let v = h.request(1, "tools/list", r#"{"cursor":"bogus"}"#);
    assert_eq!(
        v.get("error").unwrap().get("code").unwrap().as_i64(),
        Some(-32602),
        "{}",
        v.to_json()
    );
    h.finish();
}

/// A line over the cap is answered -32600 (preserving top-level primitive id)
/// and skipped; the next line is served.
#[test]
fn over_long_line_is_skipped() {
    let h = start(vec![], vec![]);
    let tx = h.tx.as_ref().unwrap();
    tx.send(br#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"pad":""#.to_vec())
        .unwrap();
    let chunk = vec![b' '; 1 << 20];
    for _ in 0..=(mh_proxy::MAX_LINE >> 20) {
        tx.send(chunk.clone()).unwrap();
    }
    tx.send(b"\"}}\n".to_vec()).unwrap();
    h.request(2, "ping", "{}");
    let out = h.finish();
    assert_eq!(out.len(), 2, "{out:?}");
    let e = out[0].get("error").unwrap();
    assert_eq!(e.get("code").unwrap().as_i64(), Some(-32600));
    // Answered with its own id (found in the line's start), so the client
    // is not left waiting.
    assert_eq!(out[0].get("id").unwrap().to_json(), "1");
    assert_eq!(out[1].get("id").unwrap().to_json(), "2");
}

// ---------- regressions from the second review ----------

/// A backend whose behaviour is scripted per start attempt.
struct Scripted {
    name: String,
    /// Start attempts so far.
    starts: AtomicU32,
    /// Each start sleeps this long.
    start_ms: u64,
    /// Starts numbered (1-based) at or below this fail.
    fail_first: u32,
    /// When set, start number `gate_start` blocks until it is opened.
    gate: Option<Arc<(Mutex<bool>, Condvar)>>,
    gate_start: u32,
    /// A successful start reports ToolsChanged through this sink.
    sink: Arc<Mutex<Option<EventSink>>>,
    emit_on_start: bool,
    lists: AtomicU32,
    /// Every list_tools after the first sleeps this long.
    later_list_ms: u64,
    calls: AtomicU32,
}

impl Scripted {
    fn new(name: &str) -> Scripted {
        Scripted {
            name: name.into(),
            starts: AtomicU32::new(0),
            start_ms: 0,
            fail_first: 0,
            gate: None,
            gate_start: 1,
            sink: Arc::new(Mutex::new(None)),
            emit_on_start: false,
            lists: AtomicU32::new(0),
            later_list_ms: 0,
            calls: AtomicU32::new(0),
        }
    }
    fn starts(&self) -> u32 {
        self.starts.load(Ordering::SeqCst)
    }
}

impl Backend for Scripted {
    fn name(&self) -> &str {
        &self.name
    }
    fn start(&self) -> Result<(), CallError> {
        let n = self.starts.fetch_add(1, Ordering::SeqCst) + 1;
        if n == self.gate_start {
            if let Some(g) = &self.gate {
                let mut open = g.0.lock().unwrap();
                while !*open {
                    open = g.1.wait(open).unwrap();
                }
            }
        }
        thread::sleep(Duration::from_millis(self.start_ms));
        if n <= self.fail_first {
            return Err(CallError::Unavailable(format!("start #{n} failed")));
        }
        if self.emit_on_start {
            if let Some(s) = self.sink.lock().unwrap().clone() {
                s(&self.name, BackendEvent::ToolsChanged);
            }
        }
        Ok(())
    }
    fn status(&self) -> BackendStatus {
        BackendStatus::default()
    }
    fn list_tools(&self) -> Result<Vec<Value>, CallError> {
        if self.lists.fetch_add(1, Ordering::SeqCst) > 0 {
            thread::sleep(Duration::from_millis(self.later_list_ms));
        }
        Ok(vec![tool("echo")])
    }
    fn call_tool(
        &self,
        tool: &str,
        _: Value,
        _: Option<Value>,
        _: &CancelToken,
    ) -> Result<Value, CallError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(format!("ran {tool}"))),
            ])]),
        )]))
    }
    fn shutdown(&self) {}
}

fn start_scripted(beta: &Arc<Scripted>, opts: Options) -> Harness {
    start_dyn(
        cfg(),
        vec![],
        vec![beta.clone() as Arc<dyn Backend>],
        vec![beta.sink.clone()],
        opts,
    )
}

/// Poll `harness_status` (ids from `first_id` up) until `backend` is
/// `failed`. A start runs on its own thread and `harness_status` does not
/// wait for it, so right after `init` or opening a gate it may still say
/// `starting` (seen on Windows under a parallel test load).
fn wait_failed(h: &Harness, first_id: i64, backend: &str) {
    let deadline = Instant::now() + DEADLINE;
    let mut id = first_id;
    loop {
        let st = status_of(h, id, backend);
        id += 1;
        match st.get("state").unwrap().as_str() {
            Some("failed") => return,
            Some("starting") => {}
            other => panic!("{backend}: unexpected state {other:?}"),
        }
        assert!(Instant::now() < deadline, "{backend} never failed");
        thread::sleep(Duration::from_millis(5));
    }
}

fn gate_open(gate: &(Mutex<bool>, Condvar)) {
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();
}

/// Concurrent calls under a failed backend share one start: each call that
/// waited on a fetch takes its result instead of starting the backend again.
#[test]
fn concurrent_calls_under_a_failed_backend_share_one_start() {
    let beta = Arc::new(Scripted {
        start_ms: 300,
        fail_first: u32::MAX,
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, no_timer());
    h.init();
    h.tool_names(1); // waits for the startup fetch to fail
    let t0 = Instant::now();
    let before = beta.starts();
    for id in 10..15 {
        h.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"beta_echo"}}}}"#
        ));
    }
    for id in 10..15 {
        let v = h.reply(&id.to_string());
        let m = v.get("error").unwrap().get("message").unwrap().to_json();
        assert!(m.contains("failed"), "{m}");
    }
    let took = t0.elapsed();
    let starts = beta.starts() - before;
    h.finish();
    assert_eq!(starts, 1, "5 concurrent calls caused {starts} starts");
    // Serial starts would take 5 x 300 ms.
    assert!(took < Duration::from_millis(1200), "took {took:?}");
}

/// A call that arrives while a fetch runs takes that fetch's result, even
/// when it fails: it does not start the backend again.
#[test]
fn call_that_waited_on_a_failed_fetch_takes_its_result() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let beta = Arc::new(Scripted {
        fail_first: u32::MAX,
        gate: Some(gate.clone()),
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, no_timer());
    h.init();
    h.send(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"beta_echo"}}"#);
    h.request(1, "ping", "{}");
    gate_open(&gate);
    let v = h.reply("5");
    let m = v.get("error").unwrap().get("message").unwrap().to_json();
    assert!(m.contains("start #1 failed"), "{m}");
    h.finish();
    assert_eq!(beta.starts(), 1);
}

/// A call cancelled while it waits for its backend's fetch stops: no
/// further start, no backend call, no reply.
#[test]
fn cancelled_call_waiting_on_a_fetch_does_no_more_work() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let beta = Arc::new(Scripted {
        fail_first: 1,
        gate: Some(gate.clone()),
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, no_timer());
    h.init();
    h.send(r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"beta_echo"}}"#);
    h.request(1, "ping", "{}");
    h.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":20}}"#);
    h.request(2, "ping", "{}");
    gate_open(&gate);
    // The gated first start now fails, on its own thread.
    wait_failed(&h, 3, "beta");
    let out = h.finish();
    assert_eq!(beta.starts(), 1, "the cancelled call started the backend");
    assert_eq!(beta.calls.load(Ordering::SeqCst), 0);
    assert!(
        !out.iter()
            .any(|v| v.get("id").map(Value::to_json).as_deref() == Some("20")),
        "{out:?}"
    );
}

/// The cancel wakes a waiting call at once: shutdown is not held up by it.
#[test]
fn cancel_wakes_a_call_waiting_on_a_fetch() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let beta = Arc::new(Scripted {
        gate: Some(gate.clone()),
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, no_timer());
    h.init();
    h.send(r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"beta_echo"}}"#);
    h.request(1, "ping", "{}");
    h.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":20}}"#);
    // Reuse id 20 until it is answered (not -32600): the cancelled call
    // has ended while its backend is still starting.
    let deadline = Instant::now() + DEADLINE;
    let mut id = 100;
    loop {
        h.send(
            r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"harness_status"}}"#,
        );
        h.request(id, "ping", "{}");
        id += 1;
        let ok = h.lines().iter().any(|v| {
            v.get("id").map(Value::to_json).as_deref() == Some("20") && v.get("result").is_some()
        });
        if ok {
            break;
        }
        assert!(Instant::now() < deadline, "the cancelled call kept waiting");
        thread::sleep(Duration::from_millis(5));
    }
    gate_open(&gate);
    h.finish();
}

/// A call to a failed backend starts it again itself; a cancel while that
/// start hangs ends the call at once (its id can be reused), not when the
/// start gives up.
#[test]
fn cancel_ends_a_call_whose_own_fetch_hangs() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let beta = Arc::new(Scripted {
        fail_first: 1,
        gate: Some(gate.clone()),
        gate_start: 2,
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, no_timer());
    h.init();
    wait_failed(&h, 50, "beta");
    let deadline = Instant::now() + DEADLINE;
    h.send(r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"beta_echo"}}"#);
    while beta.starts() < 2 {
        assert!(
            Instant::now() < deadline,
            "the call did not start the backend"
        );
        thread::sleep(Duration::from_millis(5));
    }
    h.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":20}}"#);
    let mut id = 100;
    loop {
        h.send(
            r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"harness_status"}}"#,
        );
        h.request(id, "ping", "{}");
        id += 1;
        let ok = h.lines().iter().any(|v| {
            v.get("id").map(Value::to_json).as_deref() == Some("20") && v.get("result").is_some()
        });
        if ok {
            break;
        }
        assert!(Instant::now() < deadline, "the cancelled call kept waiting");
        thread::sleep(Duration::from_millis(5));
    }
    gate_open(&gate);
    h.finish();
}

/// A ToolsChanged arriving while a call's own fetch runs: the call is
/// still routed (it waits for the newer listing instead of answering
/// "unknown tool"), and the refetch it causes runs once.
#[test]
fn call_fetch_with_tools_changed_still_routes() {
    let beta = Arc::new(Scripted {
        fail_first: 1,
        emit_on_start: true,
        later_list_ms: 300,
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, no_timer());
    h.init();
    h.tool_names(1); // startup fetch failed
    let v = h.request(2, "tools/call", r#"{"name":"beta_echo"}"#);
    assert!(
        v.get("error").is_none(),
        "call to a tool the backend lists failed: {}",
        v.to_json()
    );
    assert_eq!(text_of(&v), "ran echo");
    let end = Instant::now() + DEADLINE;
    while beta.lists.load(Ordering::SeqCst) < 2 {
        assert!(Instant::now() < end, "no refetch after ToolsChanged");
        thread::sleep(Duration::from_millis(1));
    }
    h.finish();
    assert_eq!(beta.lists.load(Ordering::SeqCst), 2);
}

/// Several ToolsChanged while a refetch runs cause one more refetch, not
/// one each.
#[test]
fn tools_changed_refetches_are_coalesced() {
    let beta = Arc::new(Scripted {
        later_list_ms: 200,
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, no_timer());
    h.init();
    h.tool_names(1);
    for _ in 0..5 {
        h.emit("beta", BackendEvent::ToolsChanged);
    }
    let end = Instant::now() + DEADLINE;
    while beta.lists.load(Ordering::SeqCst) < 3 {
        assert!(
            Instant::now() < end,
            "lists: {}",
            beta.lists.load(Ordering::SeqCst)
        );
        thread::sleep(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_millis(500));
    h.finish();
    // The startup list, one refetch, and one for the events during it.
    assert_eq!(beta.lists.load(Ordering::SeqCst), 3);
}

/// The proxy relays notifications/message, so it declares `logging`, and
/// `logging/setLevel` filters what it relays.
#[test]
fn logging_is_declared_and_set_level_filters_relayed_messages() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a, r, b]);
    let init = h.request(0, "initialize", r#"{"protocolVersion":"2025-11-25"}"#);
    let caps = init.get("result").unwrap().get("capabilities").unwrap();
    assert_eq!(
        caps.get("logging").map(Value::to_json).as_deref(),
        Some("{}")
    );
    let msg = |level: &str, data: &str| {
        parse(&format!(
            r#"{{"jsonrpc":"2.0","method":"notifications/message","params":{{"level":"{level}","data":"{data}"}}}}"#
        ))
        .unwrap()
    };
    let set = h.request(1, "logging/setLevel", r#"{"level":"warning"}"#);
    assert_eq!(set.get("result").unwrap().to_json(), "{}");
    let bad = h.request(2, "logging/setLevel", r#"{"level":"loud"}"#);
    assert_eq!(
        bad.get("error").unwrap().get("code").unwrap().as_i64(),
        Some(-32602)
    );
    h.emit("alpha", BackendEvent::Relay(msg("info", "quiet")));
    h.emit("alpha", BackendEvent::Relay(msg("error", "loud")));
    h.emit("alpha", BackendEvent::Relay(msg("weird", "unknown level")));
    h.request(3, "ping", "{}");
    let out = h.finish();
    let data: Vec<String> = out
        .iter()
        .filter(|v| v.get("method").and_then(Value::as_str) == Some("notifications/message"))
        .map(|v| v.get("params").unwrap().get("data").unwrap().to_json())
        .collect();
    assert_eq!(data, [r#""loud""#, r#""unknown level""#]);
}

/// A second call with the id of a call still in flight is rejected; the
/// first one still gets its reply.
#[test]
fn duplicate_in_flight_id_is_rejected() {
    let (a, r, b) = three();
    let h = start(vec![], vec![a.clone(), r, b]);
    h.init();
    h.tool_names(1);
    h.send(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"alpha_slow"}}"#);
    a.wait_until("the slow call", || !a.calls.lock().unwrap().is_empty());
    let v = h.request(7, "tools/call", r#"{"name":"alpha_echo"}"#);
    assert_eq!(
        v.get("error").unwrap().get("code").unwrap().as_i64(),
        Some(-32600),
        "{}",
        v.to_json()
    );
    a.release.store(true, Ordering::SeqCst);
    let end = Instant::now() + DEADLINE;
    loop {
        let replies: Vec<Value> = h
            .lines()
            .into_iter()
            .filter(|v| v.get("id").map(Value::to_json).as_deref() == Some("7"))
            .collect();
        if replies.len() == 2 {
            assert_eq!(text_of(&replies[1]), "slow done");
            break;
        }
        assert!(Instant::now() < end, "no reply to the first call");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(a.calls.lock().unwrap().len(), 1);
    h.finish();
}

/// Input EOF while the first tools/list waits for a starting backend: the
/// list thread stops waiting, and shutdown takes one drain, not two.
#[test]
fn shutdown_does_not_wait_out_a_pending_first_list() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let beta = Arc::new(Scripted {
        gate: Some(gate.clone()),
        ..Scripted::new("beta")
    });
    let h = start_scripted(&beta, Options::default());
    h.init();
    h.send(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
    h.request(2, "ping", "{}");
    let t0 = Instant::now();
    let opener = {
        let gate = gate.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(5));
            gate_open(&gate);
        })
    };
    h.finish();
    let took = t0.elapsed();
    opener.join().unwrap();
    assert!(took < Duration::from_secs(4), "shutdown took {took:?}");
}

/// A message of exactly MAX_LINE bytes is served, ended by LF or by CRLF:
/// the terminator does not count against the cap.
#[test]
fn line_of_exactly_max_line_bytes_is_served() {
    let h = start(vec![], vec![]);
    for (id, end) in [(1, &b"\n"[..]), (2, &b"\r\n"[..])] {
        let head = format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping","params":{{"pad":""#);
        let tail = b"\"}}";
        let mut line = head.into_bytes();
        line.resize(mh_proxy::MAX_LINE - tail.len(), b' ');
        line.extend_from_slice(tail);
        assert_eq!(line.len(), mh_proxy::MAX_LINE);
        line.extend_from_slice(end);
        h.tx.as_ref().unwrap().send(line).unwrap();
    }
    h.request(3, "ping", "{}");
    let out = h.finish();
    let ids: Vec<String> = out
        .iter()
        .map(|v| {
            assert!(v.get("error").is_none(), "{}", v.to_json());
            v.get("id").unwrap().to_json()
        })
        .collect();
    assert_eq!(ids, ["1", "2", "3"]);
}

/// One byte over the cap (not counting the terminator) is rejected.
#[test]
fn line_one_byte_over_max_line_is_skipped() {
    let h = start(vec![], vec![]);
    let head = br#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{"pad":""#;
    let tail = b"\"}}";
    let mut line = head.to_vec();
    line.resize(mh_proxy::MAX_LINE + 1 - tail.len(), b' ');
    line.extend_from_slice(tail);
    line.extend_from_slice(b"\r\n");
    h.tx.as_ref().unwrap().send(line).unwrap();
    h.request(2, "ping", "{}");
    let out = h.finish();
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(
        out[0].get("error").unwrap().get("code").unwrap().as_i64(),
        Some(-32600)
    );
    assert_eq!(out[1].get("id").unwrap().to_json(), "2");
}

/// A request too deep to parse is answered with its own id, and a byte
/// order mark before the first message (PowerShell writes one) is skipped.
#[test]
fn unparseable_request_is_answered_with_its_id_and_a_bom_is_skipped() {
    let h = start(vec![], vec![]);
    h.tx.as_ref()
        .unwrap()
        .send(b"\xEF\xBB\xBF{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n".to_vec())
        .unwrap();
    h.send(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"x","arguments":{}{}}}}}"#,
        "[".repeat(300),
        "]".repeat(300)
    ));
    let out = h.finish();
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(out[0].get("id").unwrap().to_json(), "1");
    assert!(out[0].get("result").is_some(), "{:?}", out[0]);
    assert_eq!(out[1].get("id").unwrap().to_json(), "2");
    assert_eq!(
        out[1].get("error").unwrap().get("code").unwrap().as_i64(),
        Some(-32700)
    );
}

// ---------- round 3: readiness, read-only subset, jobs, usage ----------

fn scratch(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("mh-proxy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Options with a project and a data folder, and fast job polling.
fn data_opts(dir: &std::path::Path) -> Options {
    let mut o = no_timer();
    o.project = Some(dir.join("project"));
    o.data_dir = Some(dir.join("data"));
    o.job_poll = Duration::from_millis(10);
    std::fs::create_dir_all(dir.join("project")).unwrap();
    o
}

fn inbox_of(dir: &std::path::Path) -> Vec<mh_core::inbox::Record> {
    mh_core::inbox::read(&mh_core::inbox::dir(&dir.join("data")))
        .into_iter()
        .map(|(_, r)| r)
        .collect()
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let end = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

fn call(h: &Harness, id: i64, name: &str, args: &str) -> Value {
    h.request(
        id,
        "tools/call",
        &format!(r#"{{"name":"{name}","arguments":{args}}}"#),
    )
}

fn jobs_waiting(h: &Harness, _id: i64) -> usize {
    // A fresh id per call: `request` finds a reply by id, and an older
    // reply with the same id would be read again.
    static NEXT: AtomicU32 = AtomicU32::new(10_000);
    let id = i64::from(NEXT.fetch_add(1, Ordering::SeqCst));
    let v = call(h, id, "harness_status", r#"{"verbose":true}"#);
    let st = parse(&text_of(&v)).unwrap();
    st.get("jobs")
        .unwrap()
        .get("waiting_on")
        .unwrap()
        .as_array()
        .unwrap()
        .len()
}

fn job_backend() -> Arc<Fake> {
    Arc::new(Fake::new(
        "alpha",
        &["start_long", "job_status", "cancel_job", "echo", "echo_job"],
    ))
}

/// The owner's requirement (C6 fallback): a job answered early is waited
/// on by the harness, and its end lands in the inbox, failed ones marked.
#[test]
fn a_job_answered_early_reaches_the_inbox_when_it_ends() {
    let dir = scratch("job-end");
    let a = job_backend();
    let h = start_opts(cfg(), vec![], vec![a.clone()], data_opts(&dir));
    h.init();
    h.tool_names(1);
    let v = call(&h, 2, "alpha_start_long", "{}");
    assert!(text_of(&v).contains("j1"));
    wait_for("the watcher's job_status", || {
        a.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(t, _, _)| t == "job_status")
    });
    let (_, args, _) = a
        .calls
        .lock()
        .unwrap()
        .iter()
        .find(|(t, _, _)| t == "job_status")
        .cloned()
        .unwrap();
    assert_eq!(args.get("job_id").and_then(Value::as_str), Some("j1"));
    assert_eq!(args.get("waitSeconds").and_then(Value::as_i64), Some(600));
    assert!(inbox_of(&dir).is_empty());
    *a.job_end.lock().unwrap() = Some("failed".into());
    wait_for("the inbox record", || !inbox_of(&dir).is_empty());
    let rec = &inbox_of(&dir)[0];
    assert_eq!(
        (
            rec.backend.as_str(),
            rec.job_id.as_str(),
            rec.status.as_str()
        ),
        ("alpha", "j1", "failed")
    );
    assert!(rec.failed);
    assert_eq!(rec.tool, "alpha_start_long");
    assert_eq!(rec.status_tool, "alpha_job_status");
    assert_eq!(rec.summary, "5 survivors");
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Probatio 0.12's finished answer: the table first, then the envelope
/// JSON without it, as two text blocks; `structuredContent` keeps the
/// table (from a real `probatio mcp` reply of the 0.12.0 build).
const TABLE_REPLY: &str = r#"{"content":[{"type":"text","text":"| file:line | change | outcome |\n|---|---|---|\n| src/lib.rs:1 | fn body -> `{ Default::default() }` | survived |\nTotals: 1 mutant: 1 survived."},{"type":"text","text":"{\"schemaVersion\":2,\"ok\":true,\"command\":\"mutate.diff\",\"summary\":\"1 changed line: 1 survived\",\"job_id\":\"{id}\",\"status\":\"{end}\"}"}]}"#;

/// A reply of two content blocks (Probatio 0.12: table first, JSON
/// second) reaches the agent unchanged, directly and through
/// harness_call; the job watch reads the status and summary from the JSON
/// block, never from the table, with or without `structuredContent`.
#[test]
fn a_table_first_reply_passes_through_and_its_job_is_read_from_the_json_block() {
    let dir = scratch("job-table");
    let a = job_backend();
    let done = TABLE_REPLY
        .replace("{id}", "j0")
        .replace("{end}", "completed");
    a.raw.lock().unwrap().push(("echo".into(), done.clone()));
    // A short list that leaves alpha_echo out: harness_call reaches it.
    let h = start_opts(
        short(r#"["alpha_start_long", "alpha_job_status"]"#),
        vec![],
        vec![a.clone()],
        data_opts(&dir),
    );
    h.init();
    h.tool_names(1);
    for (id, name, args) in [
        (2, "alpha_echo", "{}".to_string()),
        (
            3,
            "harness_call",
            r#"{"tool":"alpha_echo","arguments":{}}"#.to_string(),
        ),
    ] {
        let v = call(&h, id, name, &args);
        let result = v.get("result").unwrap();
        assert_eq!(result.to_json(), parse(&done).unwrap().to_json(), "{name}");
    }
    // A finished answer naming its job is not watched.
    assert_eq!(jobs_waiting(&h, 4), 0);
    // A job answered early whose end comes back table first.
    *a.job_raw.lock().unwrap() = Some(TABLE_REPLY.to_string());
    call(&h, 5, "alpha_start_long", "{}");
    wait_for("the watcher's job_status", || {
        a.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(t, _, _)| t == "job_status")
    });
    *a.job_end.lock().unwrap() = Some("completed".into());
    wait_for("the inbox record", || !inbox_of(&dir).is_empty());
    let rec = &inbox_of(&dir)[0];
    assert_eq!(
        (rec.job_id.as_str(), rec.status.as_str()),
        ("j1", "completed")
    );
    assert_eq!(rec.summary, "1 changed line: 1 survived");
    assert!(!rec.failed);
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// stele-context 2.7: a lookup whose index refresh takes longer than its
/// wait answers isError `building` with a job (origin "refresh"), as its
/// first index always did; a read tool's answer can carry `index_refreshed`,
/// Chisel's `map_refreshed` or `map_age` (a list reply wrapped as
/// `{"items": [...]}`), and Wikifier's `map_refreshed` can come on an error
/// reply. Each reaches the agent unchanged and none starts a job watch:
/// the building answer tells the agent to call job_status itself.
#[test]
fn refresh_notes_and_a_building_answer_pass_through_unwatched() {
    let dir = scratch("refresh-notes");
    let a = job_backend();
    let replies = [
        r#"{"content":[{"type":"text","text":"{\"error\":\"The index is being built (job j9: refreshing 40 files), so stele_find_references cannot answer yet\",\"status\":\"building\",\"job_id\":\"j9\",\"next\":\"stele_job_status job_id=\\\"j9\\\" waits until it ends\",\"index_behind\":{\"warning\":\"behind\"},\"refreshed_so_far\":3}"}],"isError":true}"#,
        r#"{"content":[{"type":"text","text":"{\"items\":[],\"map_refreshed\":\"the map was analysed at 25311c8a66, HEAD a38708367b, 2 commits behind; brought up to date in 146 ms\"}"}]}"#,
        r#"{"content":[{"type":"text","text":"{\"items\":[],\"map_age\":\"analysed at 25311c8a66, HEAD a38708367b, 2 commits behind; update job u1 is catching up\",\"auto_update_job_id\":\"u1\"}"}]}"#,
        r#"{"content":[{"type":"text","text":"{\"success\":false,\"error\":\"no such file\",\"map_refreshed\":\"1 file (1 edited) changed on disk since the map was made; refreshed it in 9 ms (1 files parsed).\"}"}],"isError":true}"#,
        r#"{"content":[{"type":"text","text":"{\"references\":[],\"index_refreshed\":\"The index was behind HEAD (built at 11111111, HEAD is 22222222); refreshed it in 40 ms (2 files indexed, 1 removed).\"}"}]}"#,
    ];
    for (i, r) in replies.iter().enumerate() {
        a.raw.lock().unwrap().retain(|_| false);
        a.raw.lock().unwrap().push(("echo".into(), r.to_string()));
        let h = start_opts(cfg(), vec![], vec![a.clone()], data_opts(&dir));
        h.init();
        h.tool_names(1);
        let v = call(&h, 2, "alpha_echo", "{}");
        assert_eq!(
            v.get("result").unwrap().to_json(),
            parse(r).unwrap().to_json(),
            "reply {i}"
        );
        assert_eq!(jobs_waiting(&h, 3), 0, "reply {i}");
        h.finish();
    }
    assert!(inbox_of(&dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A job the agent collected itself (its own job_status saw the end) is
/// never announced.
#[test]
fn a_job_the_agent_collected_is_not_announced() {
    let dir = scratch("job-collected");
    let a = job_backend();
    let h = start_opts(cfg(), vec![], vec![a.clone()], data_opts(&dir));
    h.init();
    h.tool_names(1);
    call(&h, 2, "alpha_start_long", "{}");
    *a.job_end.lock().unwrap() = Some("completed".into());
    let v = call(&h, 3, "alpha_job_status", r#"{"job_id":"j1"}"#);
    assert!(text_of(&v).contains("completed"));
    wait_for("the watch to end", || jobs_waiting(&h, 4) == 0);
    assert!(inbox_of(&dir).is_empty(), "{:?}", inbox_of(&dir));
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A job the agent cancelled is not announced either.
#[test]
fn a_cancelled_job_is_not_announced() {
    let dir = scratch("job-cancel");
    let a = job_backend();
    let h = start_opts(cfg(), vec![], vec![a.clone()], data_opts(&dir));
    h.init();
    h.tool_names(1);
    call(&h, 2, "alpha_start_long", "{}");
    call(&h, 3, "alpha_cancel_job", r#"{"job_id":"j1"}"#);
    *a.job_end.lock().unwrap() = Some("cancelled".into());
    wait_for("the watch to end", || jobs_waiting(&h, 4) == 0);
    assert!(inbox_of(&dir).is_empty());
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The backend exits while the job runs, or the session ends first: the
/// record says the job is lost, loudly.
#[test]
fn a_job_lost_to_an_exit_or_the_session_end_is_recorded() {
    let dir = scratch("job-lost");
    let a = job_backend();
    let h = start_opts(cfg(), vec![], vec![a.clone()], data_opts(&dir));
    h.init();
    h.tool_names(1);
    call(&h, 2, "alpha_start_long", "{}");
    wait_for("the watch", || jobs_waiting(&h, 3) == 1);
    h.emit("alpha", BackendEvent::Exited("exit code 3".into()));
    wait_for("the lost record", || !inbox_of(&dir).is_empty());
    let rec = &inbox_of(&dir)[0];
    assert_eq!(rec.status, "lost");
    assert!(rec.failed && rec.summary.contains("exit code 3"), "{rec:?}");
    assert!(rec.line().contains("LOST"));
    mh_core::inbox::take(&mh_core::inbox::dir(&dir.join("data")));
    // A second job, still running when the client goes away.
    *a.calls.lock().unwrap() = Vec::new();
    let v = call(
        &h,
        4,
        "alpha_echo_job",
        r#"{"job_id":"j2","status":"queued"}"#,
    );
    assert!(!is_error(&v));
    wait_for("the second watch", || jobs_waiting(&h, 5) == 1);
    h.finish();
    let recs = inbox_of(&dir);
    assert_eq!(recs.len(), 1, "{recs:?}");
    assert_eq!(
        (recs[0].job_id.as_str(), recs[0].status.as_str()),
        ("j2", "lost")
    );
    assert!(recs[0].summary.contains("session ended"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// P9: calls are counted per backend and tool and saved when the session
/// ends, zero counts included; the proxy cannot tell which agent called.
#[test]
fn calls_are_counted_and_saved_at_the_end() {
    let dir = scratch("usage");
    let (a, r, b) = three();
    let h = start_opts(cfg(), vec![], vec![a, r, b], data_opts(&dir));
    h.init();
    h.tool_names(1);
    call(&h, 2, "alpha_echo", "{}");
    call(&h, 3, "alpha_echo", "{}");
    call(&h, 4, "alpha_rpc_fail", "{}");
    call(&h, 5, "harness_status", "{}");
    h.finish();
    let s = mh_core::usage::previous(&mh_core::usage::dir(&dir.join("data"))).unwrap();
    assert!(s.ended);
    let get = |n: &str| s.backends.iter().find(|b| b.name == n).unwrap().clone();
    let alpha = get("alpha");
    assert_eq!((alpha.calls, alpha.errors), (3, 1));
    assert!(alpha.tools.contains(&("alpha_echo".to_string(), 2)));
    assert_eq!(get("beta").calls, 0);
    assert_eq!(get("harness").calls, 1);
    assert!(
        s.line()
            .starts_with("last session: beta 0 calls, relatum 0, alpha 3"),
        "{}",
        s.line()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A field report: one backend failed 108 of 175 calls and the harness
/// kept the count but not the calls. Now each backend's last failed calls
/// (tool, agent, the arguments' shape without values, the error's first
/// line, the time) are in harness_status and survive a restart.
#[test]
fn failed_calls_are_kept_with_their_shape_and_survive_a_restart() {
    let dir = scratch("faults");
    let (a, r, b) = three();
    let h = start_opts(cfg(), vec![], vec![a, r, b], data_opts(&dir));
    h.init();
    h.tool_names(1);
    call(&h, 2, "alpha_echo", "{}");
    call(
        &h,
        3,
        "alpha_rpc_fail",
        r#"{"id":"secret/note","agent":"builder-1"}"#,
    );
    call(&h, 4, "alpha_rpc_fail", r#"{"ids":"[\"a\"]"}"#);
    call(&h, 5, "alpha_rpc_fail", "{}");
    let st = parse(&text_of(&call(
        &h,
        6,
        "harness_status",
        r#"{"verbose":true}"#,
    )))
    .unwrap();
    let alpha = st
        .get("failures")
        .unwrap()
        .get("by_backend")
        .unwrap()
        .get("alpha")
        .unwrap()
        .clone();
    assert_eq!(alpha.get("errors").and_then(Value::as_i64), Some(3));
    let last = alpha.get("last").and_then(Value::as_array).unwrap().clone();
    assert_eq!(last.len(), 3);
    let first = &last[0];
    assert_eq!(
        first.get("tool").and_then(Value::as_str),
        Some("alpha_rpc_fail")
    );
    assert_eq!(
        first.get("agent").and_then(Value::as_str),
        Some("builder-1")
    );
    assert_eq!(
        first.get("args").and_then(Value::as_str),
        Some(r#"{"id":string,"agent":string}"#)
    );
    assert_eq!(
        first.get("error").and_then(Value::as_str),
        Some("bad input")
    );
    assert!(!first.to_json().contains("secret"), "{}", first.to_json());
    assert_eq!(
        last[1].get("args").and_then(Value::as_str),
        Some(r#"{"ids":string(json array)}"#)
    );
    let standing = st
        .get("failures")
        .unwrap()
        .get("standing")
        .unwrap()
        .to_json();
    assert!(
        standing.contains("alpha: 3 of 4 calls failed"),
        "{standing}"
    );
    h.finish();
    // A restarted server reads them back.
    let (a, r, b) = three();
    let h = start_opts(cfg(), vec![], vec![a, r, b], data_opts(&dir));
    h.init();
    h.tool_names(1);
    let st = parse(&text_of(&call(
        &h,
        2,
        "harness_status",
        r#"{"verbose":true}"#,
    )))
    .unwrap();
    let alpha = st
        .get("failures")
        .unwrap()
        .get("by_backend")
        .unwrap()
        .get("alpha")
        .unwrap()
        .clone();
    assert_eq!(alpha.get("errors").and_then(Value::as_i64), Some(3));
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A field report: 106 calls sent an array argument as a JSON string
/// (`{"ids":"[\"a\", \"b\"]"}`) and each failed. Where the tool's schema
/// wants an array, the proxy passes the array; anything else is untouched.
#[test]
fn a_json_array_sent_as_a_string_reaches_the_tool_as_the_array() {
    let schema = r#"{"type":"object","properties":{"ids":{"type":"array","items":{"type":"string"}},"text":{"type":"string"},"either":{"type":["array","string"]}}}"#;
    let alpha = Arc::new(Fake::new("alpha", &[]));
    *alpha.tools.lock().unwrap() = vec![parse(&format!(
        r#"{{"name":"get","description":"d","inputSchema":{schema}}}"#
    ))
    .unwrap()];
    let h = start(vec![], vec![alpha.clone()]);
    h.init();
    h.tool_names(1);
    call(
        &h,
        2,
        "alpha_get",
        r#"{"ids":"[\"a\", \"b\"]","text":"[\"x\"]","either":"[1]"}"#,
    );
    call(&h, 3, "alpha_get", r#"{"ids":"[not json"}"#);
    let calls = alpha.calls.lock().unwrap().clone();
    assert_eq!(
        calls[0].1.to_json(),
        r#"{"ids":["a","b"],"text":"[\"x\"]","either":"[1]"}"#
    );
    assert_eq!(calls[1].1.to_json(), r#"{"ids":"[not json"}"#);
    h.finish();
}

/// 5.1 / C1: harness_status says per backend whether it can answer; a
/// tool that cannot be asked is unknown, never "ready".
#[test]
fn status_reports_readiness_not_only_liveness() {
    let dir = scratch("ready");
    let json = CONFIG.replacen(
        r#""command": "beta-mcp","#,
        r#""command": "beta-mcp", "ready": {"command": ["mh-no-such-cli-xyz", "ready", "--json"], "since": "4.0.0"},"#,
        1,
    );
    let c = Config::from_json(&json, "t").unwrap();
    let (a, r, b) = three();
    let h = start_opts(c, vec![], vec![a, r, b], data_opts(&dir));
    h.init();
    h.tool_names(1);
    let beta = status_of(&h, 2, "beta");
    assert_eq!(beta.get("up").and_then(Value::as_bool), Some(true));
    let ready = beta.get("ready").unwrap();
    assert!(ready.get("ready").unwrap().is_null(), "{}", ready.to_json());
    assert_eq!(ready.get("state").and_then(Value::as_str), Some("unknown"));
    assert!(ready
        .get("summary")
        .and_then(Value::as_str)
        .unwrap()
        .contains("not installed"));
    let alpha = status_of(&h, 3, "alpha");
    assert!(alpha
        .get("ready")
        .unwrap()
        .get("summary")
        .and_then(Value::as_str)
        .unwrap()
        .contains("no ready command"));
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// 3.2 / C4: the read-only subset and the allow-list line to paste; a
/// backend whose tools carry no annotations is unknown, with the upgrade.
#[test]
fn status_publishes_the_read_only_subset() {
    let ro = Arc::new(Fake::new("alpha", &[]));
    *ro.tools.lock().unwrap() = vec![
        parse(r#"{"name":"find","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}"#).unwrap(),
        parse(r#"{"name":"write","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":false}}"#).unwrap(),
    ];
    let json = CONFIG.replacen(
        r#""command": "beta-mcp","#,
        r#""command": "beta-mcp", "ready": {"command": ["beta"], "since": "4.0.0"},"#,
        1,
    );
    let c = Config::from_json(&json, "t").unwrap();
    let b = Arc::new(Fake::new("beta", &["echo"]));
    let h = start_opts(c, vec![], vec![ro, b], no_timer());
    h.init();
    h.tool_names(1);
    let v = call(&h, 2, "harness_status", r#"{"verbose":true}"#);
    let st = parse(&text_of(&v)).unwrap();
    let ro = st.get("read_only_tools").unwrap();
    assert_eq!(ro.get("alpha").unwrap().to_json(), r#"["alpha_find"]"#);
    assert!(ro
        .get("beta")
        .unwrap()
        .as_str()
        .unwrap()
        .contains("upgrade beta to 4.0.0 or later"));
    let harness = ro.get("harness").unwrap().to_json();
    assert!(harness.contains("harness_status") && harness.contains("harness_ask"));
    let line = st.get("allow_list").unwrap().as_str().unwrap();
    assert!(line.starts_with("tools: Read, Glob, Grep, "), "{line}");
    assert!(line.contains("mcp__mem-harness__alpha_find"));
    assert!(!line.contains("alpha_write") && !line.contains('*'));
    h.finish();
}

/// P4: harness_ask returns the tool with its schema; harness_lint_brief
/// sizes a brief in the project.
#[test]
fn ask_and_lint_brief_answer_in_one_call() {
    let dir = scratch("ask");
    let (a, r, b) = three();
    let h = start_opts(cfg(), vec![], vec![a, r, b], data_opts(&dir));
    h.init();
    h.tool_names(1);
    let v = call(&h, 2, "harness_ask", r#"{"question":"who holds a file?"}"#);
    let ans = parse(&text_of(&v)).unwrap();
    let first = &ans.get("tools").unwrap().as_array().unwrap()[0];
    assert_eq!(
        first.get("tool").and_then(Value::as_str),
        Some("alpha_take_lock")
    );
    assert!(first.get("inputSchema").is_some());
    let v = call(&h, 3, "harness_ask", "{}");
    assert!(is_error(&v));
    std::fs::write(dir.join("project").join("a.md"), "x".repeat(40)).unwrap();
    let v = call(&h, 4, "harness_lint_brief", r#"{"text":"read a.md first"}"#);
    let ans = parse(&text_of(&v)).unwrap();
    assert_eq!(ans.get("tokens").and_then(Value::as_i64), Some(10));
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Item 9: an older store tool that refuses a write without its store
/// gets the fix named in its answer.
#[test]
fn a_store_tool_failing_without_its_store_names_harness_init() {
    let dir = scratch("init-hint");
    let json = CONFIG.replacen(
        r#""ownership""#,
        r#""stores": [{"tool":"relatum","dir":".swarmnotes","init":["relatum","init"]}], "ownership""#,
        1,
    );
    let c = Config::from_json(&json, "t").unwrap();
    let r = Arc::new(Fake::new("relatum", &["relatum_err_result", "relatum_get"]));
    let mut opts = data_opts(&dir);
    // Its own folder, so no .swarmnotes above it is found.
    let project = dir.join("project");
    opts.project = Some(project.clone());
    let h = start_opts(c, vec![], vec![r], opts);
    h.init();
    h.tool_names(1);
    let v = call(&h, 2, "relatum_err_result", "{}");
    assert!(is_error(&v));
    let all = v.get("result").unwrap().get("content").unwrap().to_json();
    let has_store = project.ancestors().any(|a| a.join(".swarmnotes").exists());
    if !has_store {
        assert!(all.contains("call harness_init"), "{all}");
    }
    std::fs::create_dir_all(project.join(".swarmnotes")).unwrap();
    let v = call(&h, 3, "relatum_err_result", "{}");
    let all = v.get("result").unwrap().get("content").unwrap().to_json();
    assert!(!all.contains("harness_init"), "{all}");
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- the registry feed (Sigillum wiring) ----------

const SEAL_CONFIG: &str = r#"{
  "version": 1,
  "backends": [
    { "name": "libellus", "command": "libellus-mcp", "strip_prefix": "libellus_" },
    { "name": "relatum", "command": "relatum-mcp", "strip_prefix": "relatum_" },
    { "name": "hub", "command": "coordinationhub" }
  ]
}"#;

fn seal_calls(hub: &Fake) -> Vec<Value> {
    hub.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _, _)| t == "seal_put")
        .map(|(_, a, _)| a.clone())
        .collect()
}

fn seal_feed(h: &Harness, id: i64) -> Value {
    let v = call(h, id, "harness_status", r#"{"verbose":true}"#);
    parse(&text_of(&v))
        .unwrap()
        .get("seal_feed")
        .unwrap()
        .clone()
}

/// A Libellus or Relatum write that succeeds has every {ref, stamp} in
/// its reply sealed in the hub for the calling agent; the reply reaches
/// the agent unchanged; reads and failed writes feed nothing.
#[test]
fn writes_feed_their_seals_to_the_hub() {
    let c = Config::from_json(SEAL_CONFIG, "t").unwrap();
    let l = Arc::new(Fake::new(
        "libellus",
        &["libellus_note", "libellus_resolve", "libellus_get"],
    ));
    let note_reply =
        r#"{"id":"q1","ref":"libellus:explore-1/q1","status":"open","stamp":"sha256-c1:aa"}"#;
    l.canned.lock().unwrap().extend([
        ("libellus_note".to_string(), note_reply.to_string(), false),
        (
            "libellus_resolve".to_string(),
            r#"{"resolved":[{"ref":"libellus:main/a","status":"resolved","stamp":"sha256-c1:b1"},{"ref":"libellus:main/b","status":"resolved","stamp":"sha256-c1:b2"}]}"#.to_string(),
            false,
        ),
        (
            "libellus_get".to_string(),
            r#"{"ref":"libellus:main/a","stamp":"sha256-c1:b1"}"#.to_string(),
            false,
        ),
    ]);
    let r = Arc::new(Fake::new("relatum", &["relatum_new", "relatum_edit"]));
    r.canned.lock().unwrap().extend([
        (
            "relatum_new".to_string(),
            r#"{"id":"net/x","written":[{"ref":"relatum:net/x","stamp":"sha256-c1:cc"}]}"#
                .to_string(),
            false,
        ),
        (
            "relatum_edit".to_string(),
            r#"{"ref":"relatum:net/x","stamp":"sha256-c1:dd","error":"conflict"}"#.to_string(),
            true,
        ),
    ]);
    let hub = Arc::new(Fake::new("hub", &["seal_put", "who"]));
    let h = start_opts(
        c,
        vec![],
        vec![l.clone(), r.clone(), hub.clone()],
        no_timer(),
    );
    h.init();
    h.tool_names(1);
    let v = call(
        &h,
        2,
        "libellus_note",
        r#"{"agent":"explore-1","text":"x"}"#,
    );
    assert_eq!(text_of(&v), note_reply, "the reply is unchanged");
    hub.wait_until("the note's seal", || seal_calls(&hub).len() == 1);
    assert_eq!(
        seal_calls(&hub)[0].to_json(),
        r#"{"agent_id":"explore-1","items":[{"ref":"libellus:explore-1/q1","stamp":"sha256-c1:aa"}]}"#
    );
    call(&h, 3, "libellus_resolve", r#"{"ids":["a","b"]}"#);
    hub.wait_until("the resolve rows", || seal_calls(&hub).len() == 2);
    let second = seal_calls(&hub)[1].to_json();
    assert_eq!(
        second,
        r#"{"agent_id":"main","items":[{"ref":"libellus:main/a","stamp":"sha256-c1:b1","state":"done","delivers":["libellus:main/a@sha256-c1:b1"]},{"ref":"libellus:main/b","stamp":"sha256-c1:b2","state":"done","delivers":["libellus:main/b@sha256-c1:b2"]}]}"#,
        "a resolved note is closed in the hub"
    );
    call(
        &h,
        4,
        "relatum_new",
        r#"{"author":"builder-7","id":"net/x"}"#,
    );
    hub.wait_until("relatum's written[]", || seal_calls(&hub).len() == 3);
    assert_eq!(
        seal_calls(&hub)[2].to_json(),
        r#"{"agent_id":"builder-7","items":[{"ref":"relatum:net/x","stamp":"sha256-c1:cc"}]}"#
    );
    // A read and a failed write feed nothing.
    call(&h, 5, "libellus_get", r#"{"id":"a"}"#);
    let v = call(&h, 6, "relatum_edit", r#"{"id":"net/x"}"#);
    assert!(is_error(&v));
    let st = seal_feed(&h, 7);
    assert_eq!(st.get("fed").and_then(Value::as_i64), Some(3));
    assert_eq!(st.get("sealed").and_then(Value::as_i64), Some(4));
    assert_eq!(st.get("failed").and_then(Value::as_i64), Some(0));
    assert_eq!(seal_calls(&hub).len(), 3);
    h.finish();
}

/// Field report 2026-12-11 (F2): notes a reply names without their state
/// (a new state's `retired` ids, a lane's or a keep's `ids`, a batch's
/// items) are read with `libellus_get` and sealed as they now stand, so
/// the hub's "Open work" never keeps a retired state or an answered
/// question open.
#[test]
fn retired_and_lane_resolved_notes_are_read_and_sealed_closed() {
    let c = Config::from_json(SEAL_CONFIG, "t").unwrap();
    let l = Arc::new(Fake::new(
        "libellus",
        &["libellus_note", "libellus_resolve", "libellus_get"],
    ));
    l.canned.lock().unwrap().extend([
        (
            "libellus_note".to_string(),
            r#"{"ref":"libellus:main/state-two","id":"state-two","kind":"context","status":"resolved","stamp":"sha256-c1:b2","retired":["state-one"]}"#.to_string(),
            false,
        ),
        (
            "libellus_resolve".to_string(),
            r#"{"lane":"cut","resolved":1,"ids":["q/one"],"outcome":"done"}"#.to_string(),
            false,
        ),
    ]);
    l.by_id.lock().unwrap().extend([
        (
            "libellus_get".to_string(),
            "state-one".to_string(),
            r#"{"id":"state-one","ref":"libellus:main/state-one","kind":"context","status":"resolved","body":"Outcome: SUPERSEDED: by state-two","superseded":true,"stamp":"sha256-c1:c3"}"#.to_string(),
        ),
        (
            "libellus_get".to_string(),
            "q/one".to_string(),
            r#"{"id":"q/one","ref":"libellus:main/q/one","kind":"question","status":"resolved","body":"Outcome: done","lane":"cut","stamp":"sha256-c1:d4"}"#.to_string(),
        ),
    ]);
    let r = Arc::new(Fake::new("relatum", &["relatum_new"]));
    let hub = Arc::new(Fake::new("hub", &["seal_put"]));
    let h = start_opts(c, vec![], vec![l.clone(), r, hub.clone()], no_timer());
    h.init();
    h.tool_names(1);
    call(
        &h,
        2,
        "libellus_note",
        r#"{"agent":"main","kind":"context","summary":"s"}"#,
    );
    hub.wait_until("the state's seals", || seal_calls(&hub).len() == 1);
    assert_eq!(
        seal_calls(&hub)[0].to_json(),
        r#"{"agent_id":"main","items":[{"ref":"libellus:main/state-two","stamp":"sha256-c1:b2","state":"done","delivers":["libellus:main/state-two@sha256-c1:b2"]},{"ref":"libellus:main/state-one","stamp":"sha256-c1:c3","state":"superseded","replaced_by":"libellus:main/state-two"}]}"#
    );
    call(
        &h,
        3,
        "libellus_resolve",
        r#"{"agent":"main","lane":"cut"}"#,
    );
    hub.wait_until("the lane's seals", || seal_calls(&hub).len() == 2);
    assert_eq!(
        seal_calls(&hub)[1].to_json(),
        r#"{"agent_id":"main","items":[{"ref":"libellus:main/q/one","stamp":"sha256-c1:d4","state":"done","delivers":["libellus:main/q/one@sha256-c1:d4"]}]}"#
    );
    let gets: Vec<String> = l
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _, _)| t == "libellus_get")
        .map(|(_, a, _)| a.to_json())
        .collect();
    assert_eq!(
        gets,
        [
            r#"{"agent":"main","id":"state-one"}"#,
            r#"{"agent":"main","id":"q/one"}"#
        ]
    );
    h.finish();
}

/// Seals reach the hub in the order of the writes they follow: a note
/// whose seal needs a read first (a batch item) is not overtaken by its
/// resolve, which would leave the answered question open in the hub.
#[test]
fn seals_reach_the_hub_in_the_order_of_their_writes() {
    let c = Config::from_json(SEAL_CONFIG, "t").unwrap();
    let l = Arc::new(Fake::new(
        "libellus",
        &["libellus_note", "libellus_resolve", "libellus_get"],
    ));
    l.canned.lock().unwrap().extend([
        (
            "libellus_note".to_string(),
            r#"{"written":1,"ids":["q1"],"notes":[{"id":"q1","ref":"libellus:main/q1","stamp":"sha256-c1:a1"}]}"#.to_string(),
            false,
        ),
        (
            "libellus_resolve".to_string(),
            r#"{"id":"q1","ref":"libellus:main/q1","kind":"question","status":"resolved","stamp":"sha256-c1:a2"}"#.to_string(),
            false,
        ),
    ]);
    l.by_id.lock().unwrap().push((
        "libellus_get".to_string(),
        "q1".to_string(),
        r#"{"id":"q1","ref":"libellus:main/q1","kind":"question","status":"open","stamp":"sha256-c1:a1"}"#.to_string(),
    ));
    l.by_id_delay.store(300, Ordering::SeqCst);
    let r = Arc::new(Fake::new("relatum", &["relatum_new"]));
    let hub = Arc::new(Fake::new("hub", &["seal_put"]));
    let h = start_opts(c, vec![], vec![l, r, hub.clone()], no_timer());
    h.init();
    h.tool_names(1);
    call(&h, 2, "libellus_note", r#"{"agent":"main","notes":[]}"#);
    call(&h, 3, "libellus_resolve", r#"{"agent":"main","id":"q1"}"#);
    hub.wait_until("both seals", || seal_calls(&hub).len() == 2);
    let states: Vec<String> = seal_calls(&hub).iter().map(|a| a.to_json()).collect();
    assert!(
        !states[0].contains(r#""state""#),
        "the note's open seal first: {states:?}"
    );
    assert!(
        states[1].contains(r#""state":"done""#),
        "then the resolve: {states:?}"
    );
    h.finish();
}

/// The hub refusing a seal (or being too old to take one) never touches
/// the write's reply; it is counted in harness_status's seal_feed.
#[test]
fn a_refused_seal_is_reported_in_status_not_in_the_reply() {
    let c = Config::from_json(SEAL_CONFIG, "t").unwrap();
    let l = Arc::new(Fake::new("libellus", &["libellus_note"]));
    let note_reply = r#"{"ref":"libellus:main/q1","status":"open","stamp":"sha256-c1:aa"}"#;
    l.canned
        .lock()
        .unwrap()
        .push(("libellus_note".into(), note_reply.into(), false));
    let r = Arc::new(Fake::new("relatum", &["relatum_new"]));
    let hub = Arc::new(Fake::new("hub", &["seal_put"]));
    hub.canned.lock().unwrap().push((
        "seal_put".into(),
        "seal_put: libellus:main/q1 is owned by \"lead\"".into(),
        true,
    ));
    let h = start_opts(c, vec![], vec![l, r, hub.clone()], no_timer());
    h.init();
    h.tool_names(1);
    let v = call(&h, 2, "libellus_note", r#"{"text":"x"}"#);
    assert!(!is_error(&v));
    assert_eq!(text_of(&v), note_reply);
    let id = std::cell::Cell::new(3);
    wait_for("the failure counted", || {
        id.set(id.get() + 1);
        seal_feed(&h, id.get())
            .get("failed")
            .and_then(Value::as_i64)
            == Some(1)
    });
    let st = seal_feed(&h, 100);
    let last = st.get("last_error").and_then(Value::as_str).unwrap();
    assert!(
        last.starts_with("libellus_note: seals not recorded in the hub: "),
        "{last}"
    );
    assert!(last.contains("owned by"), "{last}");
    h.finish();

    // A hub without seal_put (before 1.5.0) is not called; the status says why.
    let c = Config::from_json(SEAL_CONFIG, "t").unwrap();
    let l = Arc::new(Fake::new("libellus", &["libellus_note"]));
    l.canned
        .lock()
        .unwrap()
        .push(("libellus_note".into(), note_reply.into(), false));
    let r = Arc::new(Fake::new("relatum", &["relatum_new"]));
    let old = Arc::new(Fake::new("hub", &["who"]));
    *old.version.lock().unwrap() = Some("1.4.2".into());
    let h = start_opts(c, vec![], vec![l, r, old.clone()], no_timer());
    h.init();
    h.tool_names(1);
    let v = call(&h, 2, "libellus_note", r#"{"text":"x"}"#);
    assert_eq!(text_of(&v), note_reply);
    let st = seal_feed(&h, 3);
    assert_eq!(st.get("failed").and_then(Value::as_i64), Some(1));
    let last = st
        .get("last_error")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    assert!(last.contains("(1.4.2) is older than 1.5.0"), "{last}");
    assert!(last.contains("upgrade CoordinationHub"), "{last}");
    assert!(seal_calls(&old).is_empty());
    h.finish();

    // A field report: the same "upgrade" message with a 1.7.0 hub, whose
    // seals group the project's AGENTS.md had switched off. The message
    // names that cause and the line.
    let dir = scratch("seal-agents-md");
    let opts = data_opts(&dir);
    std::fs::write(
        dir.join("project").join("AGENTS.md"),
        "```agent-tools\ncoordinationhub: tools core, locks, messages\n```\n",
    )
    .unwrap();
    let c = Config::from_json(SEAL_CONFIG, "t").unwrap();
    let l = Arc::new(Fake::new("libellus", &["libellus_note"]));
    l.canned
        .lock()
        .unwrap()
        .push(("libellus_note".into(), note_reply.into(), false));
    let r = Arc::new(Fake::new("relatum", &["relatum_new"]));
    let off = Arc::new(Fake::new("hub", &["who"]));
    *off.version.lock().unwrap() = Some("1.7.0".into());
    let h = start_opts(c, vec![], vec![l, r, off.clone()], opts);
    h.init();
    h.tool_names(1);
    call(&h, 2, "libellus_note", r#"{"text":"x"}"#);
    let st = seal_feed(&h, 3);
    let last = st
        .get("last_error")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    assert!(
        last.contains(r#"AGENTS.md agent-tools line "coordinationhub: tools core, locks, messages" leaves it out"#),
        "{last}"
    );
    assert!(!last.contains("upgrade"), "{last}");
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// With the hub's seals group switched off, nothing is fed.
#[test]
fn seals_switched_off_feed_nothing() {
    let json = SEAL_CONFIG.replace(
        r#"{ "name": "hub", "command": "coordinationhub" }"#,
        r#"{ "name": "hub", "command": "coordinationhub", "disable_env": "COORDINATIONHUB_DISABLE", "disable": [{"what": "seals", "why": "off"}] }"#,
    );
    let c = Config::from_json(&json, "t").unwrap();
    let l = Arc::new(Fake::new("libellus", &["libellus_note"]));
    l.canned.lock().unwrap().push((
        "libellus_note".into(),
        r#"{"ref":"libellus:main/q1","status":"open","stamp":"sha256-c1:aa"}"#.into(),
        false,
    ));
    let r = Arc::new(Fake::new("relatum", &["relatum_new"]));
    let hub = Arc::new(Fake::new("hub", &["seal_put"]));
    let h = start_opts(c, vec![], vec![l, r, hub.clone()], no_timer());
    h.init();
    h.tool_names(1);
    call(&h, 2, "libellus_note", r#"{"text":"x"}"#);
    let st = seal_feed(&h, 3);
    assert_eq!(st.get("fed").and_then(Value::as_i64), Some(0));
    assert_eq!(st.get("failed").and_then(Value::as_i64), Some(0));
    h.finish();
    assert!(seal_calls(&hub).is_empty());
}

// ---------- the short list (listed_tools) and harness_call ----------

/// CONFIG with `listed_tools` set to `list` (a JSON value).
fn short_json(base: &str, list: &str) -> String {
    let at = base.find('{').unwrap() + 1;
    format!(
        "{}\n  \"listed_tools\": {list},{}",
        &base[..at],
        &base[at..]
    )
}

fn short(list: &str) -> Config {
    Config::from_json(&short_json(CONFIG, list), "t").unwrap()
}

fn status_json(h: &Harness, id: i64) -> Value {
    parse(&text_of(&call(
        h,
        id,
        "harness_status",
        r#"{"verbose":true}"#,
    )))
    .unwrap()
}

fn instructions_of(h: &Harness) -> String {
    h.reply("0")
        .get("result")
        .unwrap()
        .get("instructions")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

/// The field report's ask (2026-12-09, item 3): a project lists the tools
/// it uses; the harness's own tools are always listed, harness_call among
/// them, and harness_status says how many are listed of how many are on
/// and which entries match nothing.
#[test]
fn a_short_list_lists_only_its_tools_and_the_harness_tools() {
    let (a, r, b) = three();
    let brief = native("harness_brief", |_| Err("unused".into()));
    let c = short(r#"["alpha_echo", "relatum_*", "beta_nothing"]"#);
    let h = start_opts(c, vec![brief], vec![a, r, b], no_timer());
    h.init();
    assert_eq!(
        h.tool_names(1),
        [
            "harness_status",
            "harness_ask",
            "harness_lint_brief",
            "harness_code_impact",
            "harness_verify_diff",
            "harness_remember",
            "harness_recall",
            "harness_call",
            "harness_brief",
            "alpha_echo",
            "relatum_get",
            "relatum_new"
        ]
    );
    assert!(
        instructions_of(&h).contains("harness_call {tool, arguments} runs one not listed"),
        "{}",
        instructions_of(&h)
    );
    let st = status_json(&h, 2);
    let tools = st.get("tools").unwrap();
    assert_eq!(tools.get("listed").and_then(Value::as_i64), Some(12));
    assert_eq!(tools.get("on").and_then(Value::as_i64), Some(19));
    let unmatched = tools.get("unmatched").unwrap().to_json();
    assert!(
        unmatched.contains("beta_nothing: matches no tool that is on in beta"),
        "{unmatched}"
    );
    assert!(!unmatched.contains("relatum_*") && !unmatched.contains("alpha_echo"));
    h.finish();

    // Unset: every tool is listed, no harness_call, no line about it.
    let (a, r, b) = three();
    let h = start(vec![], vec![a, r, b]);
    h.init();
    let names = h.tool_names(1);
    assert!(!names.contains(&"harness_call".to_string()));
    assert!(names.contains(&"alpha_block".to_string()));
    assert!(!instructions_of(&h).contains("harness_call"));
    let tools = status_json(&h, 2).get("tools").unwrap().clone();
    assert_eq!(tools.get("listed"), tools.get("on"));
    assert!(tools.get("listed_tools").unwrap().is_null());
    let v = call(&h, 3, "harness_call", r#"{"tool":"alpha_echo"}"#);
    assert!(v.get("error").is_some(), "{}", v.to_json());
    h.finish();
}

/// The id-free part of a reply: its result or its error.
fn body(v: &Value) -> String {
    v.get("result")
        .or_else(|| v.get("error"))
        .unwrap_or_else(|| panic!("no result or error: {}", v.to_json()))
        .to_json()
}

/// harness_call answers exactly as the tool itself: same arguments and
/// `_meta` reach the backend, same reply, same errors; a tool that is off
/// (ownership, hide_tools) stays off, even when the short list names it.
#[test]
fn harness_call_answers_as_the_tool_itself_and_never_reaches_a_tool_that_is_off() {
    let base = CONFIG.replacen(
        r#""command": "beta-mcp","#,
        r#""command": "beta-mcp", "hide_tools": ["secret"],"#,
        1,
    );
    let c = Config::from_json(&short_json(&base, r#"["beta_*", "harness_status"]"#), "t").unwrap();
    let (a, r, _) = three();
    let b = Arc::new(Fake::new("beta", &["echo", "secret"]));
    let h = start_opts(c, vec![], vec![a.clone(), r, b], no_timer());
    h.init();
    let names = h.tool_names(1);
    assert!(names.contains(&"beta_echo".to_string()));
    assert!(!names
        .iter()
        .any(|n| n == "beta_secret" || n == "beta_take_lock"));
    let mut id = 10;
    let mut both = |name: &str, args: &str, meta: &str| {
        id += 2;
        let direct = h.request(
            id,
            "tools/call",
            &format!(r#"{{"name":"{name}","arguments":{args}{meta}}}"#),
        );
        let via = h.request(
            id + 1,
            "tools/call",
            &format!(
                r#"{{"name":"harness_call","arguments":{{"tool":"{name}","arguments":{args}}}{meta}}}"#
            ),
        );
        assert_eq!(body(&direct), body(&via), "{name}");
        body(&via)
    };
    let echo = both(
        "alpha_take_lock",
        r#"{"n":1.50,"s":"x"}"#,
        r#","_meta":{"progressToken":"p"}"#,
    );
    assert!(
        echo.contains(r#"\"args\":{\"n\":1.50,\"s\":\"x\"}"#),
        "{echo}"
    );
    assert!(
        echo.contains(r#"\"meta\":{\"progressToken\":\"p\"}"#),
        "{echo}"
    );
    {
        let calls = a.calls.lock().unwrap();
        let n = calls.len();
        assert_eq!(calls[n - 1], calls[n - 2]);
    }
    assert!(both("alpha_rpc_fail", "{}", "").contains("bad input"));
    assert!(both("alpha_down", "{}", "").contains("reinstall"));
    assert!(both("alpha_late", "{}", "").contains("did not answer in time"));
    assert!(both("alpha_nope", "{}", "").contains("unknown tool"));
    // Off by the ownership table, and hidden by hide_tools.
    let off = both("beta_take_lock", "{}", "");
    assert!(
        off.contains("unknown tool") && off.contains("owned by alpha"),
        "{off}"
    );
    assert!(both("beta_secret", "{}", "").contains("unknown tool"));
    // A native through harness_call works too.
    let v = call(
        &h,
        49,
        "harness_call",
        r#"{"tool":"harness_status","arguments":{"verbose":true}}"#,
    );
    assert!(text_of(&v).contains("seal_feed"), "{}", v.to_json());
    // Its own arguments wrong: an error result with the fix.
    let v = call(&h, 50, "harness_call", "{}");
    assert!(
        is_error(&v) && text_of(&v).contains("give tool"),
        "{}",
        v.to_json()
    );
    assert!(text_of(&v).contains("Fix: call harness_call with"));
    let v = call(&h, 51, "harness_call", r#"{"tool":"harness_call"}"#);
    assert!(is_error(&v) && text_of(&v).contains("cannot call itself"));
    h.finish();
}

/// Everything the server does around a call happens for a harness_call
/// too, under the real tool's name: the job watch and inbox, the agent
/// collecting its own job, and the usage counts.
#[test]
fn harness_call_gets_the_job_watch_and_the_usage_counts() {
    let dir = scratch("call-jobs");
    let a = job_backend();
    let h = start_opts(short("[]"), vec![], vec![a.clone()], data_opts(&dir));
    h.init();
    assert!(!h.tool_names(1).iter().any(|n| n.starts_with("alpha_")));
    let v = call(&h, 2, "harness_call", r#"{"tool":"alpha_start_long"}"#);
    assert!(text_of(&v).contains("j1"));
    wait_for("the watcher's job_status", || {
        a.calls
            .lock()
            .unwrap()
            .iter()
            .any(|(t, _, _)| t == "job_status")
    });
    *a.job_end.lock().unwrap() = Some("failed".into());
    wait_for("the inbox record", || !inbox_of(&dir).is_empty());
    let rec = &inbox_of(&dir)[0];
    assert_eq!(
        (rec.tool.as_str(), rec.job_id.as_str()),
        ("alpha_start_long", "j1")
    );
    assert_eq!(rec.status_tool, "alpha_job_status");
    mh_core::inbox::take(&mh_core::inbox::dir(&dir.join("data")));
    // A job the agent collects itself through harness_call is not announced.
    call(
        &h,
        3,
        "harness_call",
        r#"{"tool":"alpha_echo_job","arguments":{"job_id":"j2","status":"queued"}}"#,
    );
    let v = call(
        &h,
        4,
        "harness_call",
        r#"{"tool":"alpha_job_status","arguments":{"job_id":"j2"}}"#,
    );
    assert!(text_of(&v).contains("failed"));
    wait_for("the watch to end", || jobs_waiting(&h, 5) == 0);
    assert!(inbox_of(&dir).is_empty(), "{:?}", inbox_of(&dir));
    call(&h, 6, "harness_call", r#"{"tool":"alpha_echo"}"#);
    h.finish();
    let s = mh_core::usage::previous(&mh_core::usage::dir(&dir.join("data"))).unwrap();
    let get = |n: &str| s.backends.iter().find(|b| b.name == n).unwrap().clone();
    let alpha = get("alpha");
    for t in [
        "alpha_start_long",
        "alpha_echo_job",
        "alpha_job_status",
        "alpha_echo",
    ] {
        assert!(
            alpha.tools.contains(&(t.to_string(), 1)),
            "{t}: {:?}",
            alpha.tools
        );
    }
    assert_eq!((alpha.calls, alpha.errors), (4, 0));
    assert!(
        !get("harness")
            .tools
            .iter()
            .any(|(t, _)| t == "harness_call"),
        "{:?}",
        get("harness").tools
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A note or rule written through harness_call feeds its seals to the hub
/// as a direct write does; a store tool failing for want of its store
/// names harness_init either way.
#[test]
fn harness_call_feeds_seals_and_names_harness_init() {
    let c = Config::from_json(&short_json(SEAL_CONFIG, r#"["hub_*"]"#), "t").unwrap();
    let l = Arc::new(Fake::new("libellus", &["libellus_note"]));
    let note_reply =
        r#"{"id":"q1","ref":"libellus:explore-1/q1","status":"open","stamp":"sha256-c1:aa"}"#;
    l.canned
        .lock()
        .unwrap()
        .push(("libellus_note".into(), note_reply.into(), false));
    let r = Arc::new(Fake::new("relatum", &["relatum_new"]));
    let hub = Arc::new(Fake::new("hub", &["seal_put"]));
    let h = start_opts(c, vec![], vec![l, r, hub.clone()], no_timer());
    h.init();
    assert!(!h.tool_names(1).contains(&"libellus_note".to_string()));
    let v = call(
        &h,
        2,
        "harness_call",
        r#"{"tool":"libellus_note","arguments":{"agent":"explore-1","text":"x"}}"#,
    );
    assert_eq!(text_of(&v), note_reply);
    hub.wait_until("the note's seal", || seal_calls(&hub).len() == 1);
    assert_eq!(
        seal_calls(&hub)[0].to_json(),
        r#"{"agent_id":"explore-1","items":[{"ref":"libellus:explore-1/q1","stamp":"sha256-c1:aa"}]}"#
    );
    h.finish();

    let dir = scratch("call-init");
    let json = CONFIG.replacen(
        r#""ownership""#,
        r#""stores": [{"tool":"relatum","dir":".swarmnotes","init":["relatum","init"]}], "ownership""#,
        1,
    );
    let c = Config::from_json(&short_json(&json, "[]"), "t").unwrap();
    let r = Arc::new(Fake::new("relatum", &["relatum_err_result"]));
    let opts = data_opts(&dir);
    let project = dir.join("project");
    let h = start_opts(c, vec![], vec![r], opts);
    h.init();
    h.tool_names(1);
    let v = call(&h, 2, "harness_call", r#"{"tool":"relatum_err_result"}"#);
    assert!(is_error(&v));
    let all = v.get("result").unwrap().get("content").unwrap().to_json();
    if !project.ancestors().any(|a| a.join(".swarmnotes").exists()) {
        assert!(all.contains("call harness_init"), "{all}");
    }
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A harness_call is cancelled by its own request id, and one under a
/// backend whose first start failed starts it, as a direct call does.
#[test]
fn harness_call_is_cancelled_and_starts_a_failed_backend_like_a_direct_call() {
    let (a, r, _) = three();
    let beta = Arc::new(Fake::new("beta", &["echo"]));
    beta.flaky_starts.store(1, Ordering::SeqCst);
    let h = start_opts(short("[]"), vec![], vec![a.clone(), r, beta], no_timer());
    h.init();
    h.tool_names(1);
    h.send(r#"{"jsonrpc":"2.0","id":"c-8","method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"alpha_block"}}}"#);
    a.wait_until("the call to arrive", || !a.calls.lock().unwrap().is_empty());
    h.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"c-8"}}"#);
    a.wait_until("the cancel", || a.saw_cancel.load(Ordering::SeqCst));
    let v = call(&h, 2, "harness_call", r#"{"tool":"beta_echo"}"#);
    assert!(text_of(&v).contains(r#""tool":"echo""#), "{}", v.to_json());
    let out = h.finish();
    assert!(
        !out.iter()
            .any(|v| v.get("id").map(Value::to_json).as_deref() == Some(r#""c-8""#)),
        "{out:?}"
    );
}

/// The list the client holds changes only when a listed tool comes or
/// goes: a backend adding a tool the short list leaves out sends nothing.
#[test]
fn list_changed_is_sent_only_for_listed_tools() {
    let (a, r, b) = three();
    let h = start_opts(
        short(r#"["beta_fresh"]"#),
        vec![],
        vec![a, r, b.clone()],
        no_timer(),
    );
    h.init();
    h.tool_names(1);
    let lists = b.lists.load(Ordering::SeqCst);
    b.tools.lock().unwrap().push(tool("quiet"));
    h.emit("beta", BackendEvent::ToolsChanged);
    b.wait_until("the refetch", || b.lists.load(Ordering::SeqCst) > lists);
    // On, though not listed.
    let v = call(&h, 2, "harness_call", r#"{"tool":"beta_quiet"}"#);
    assert!(text_of(&v).contains(r#""tool":"quiet""#), "{}", v.to_json());
    b.tools.lock().unwrap().push(tool("fresh"));
    h.emit("beta", BackendEvent::ToolsChanged);
    h.wait("list_changed", is_list_changed);
    let names = h.tool_names(3);
    assert!(
        names.contains(&"beta_fresh".to_string()) && !names.contains(&"beta_quiet".to_string())
    );
    let out = h.finish();
    assert_eq!(
        out.iter().filter(|v| is_list_changed(v)).count(),
        1,
        "{out:?}"
    );
}

/// A reviewer's allow-list names only listed tools (an agent cannot call
/// a tool the client was never shown, and harness_call is not read-only);
/// status says which read-only tools the short list keeps out, with the
/// fix. harness_ask gives an unlisted tool with its harness_call.
#[test]
fn the_allow_list_names_listed_tools_and_ask_offers_harness_call() {
    let ro = Arc::new(Fake::new("alpha", &[]));
    *ro.tools.lock().unwrap() = vec![
        parse(r#"{"name":"find","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}"#).unwrap(),
        parse(r#"{"name":"take_lock","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":false}}"#).unwrap(),
    ];
    let h = start_opts(short(r#"["beta_*"]"#), vec![], vec![ro], no_timer());
    h.init();
    h.tool_names(1);
    let st = status_json(&h, 2);
    let line = st.get("allow_list").unwrap().as_str().unwrap();
    assert!(line.contains("mcp__mem-harness__harness_ask"), "{line}");
    assert!(
        !line.contains("alpha_find") && !line.contains("harness_call"),
        "{line}"
    );
    let note = st
        .get("read_only_not_listed")
        .and_then(Value::as_str)
        .unwrap();
    assert!(
        note.contains("alpha_find") && note.contains("add it to listed_tools"),
        "{note}"
    );
    let v = call(&h, 3, "harness_ask", r#"{"question":"who holds a file?"}"#);
    let ans = parse(&text_of(&v)).unwrap();
    let first = &ans.get("tools").unwrap().as_array().unwrap()[0];
    assert_eq!(
        first.get("tool").and_then(Value::as_str),
        Some("alpha_take_lock")
    );
    assert!(first.get("inputSchema").is_some());
    assert!(first
        .get("not_listed")
        .and_then(Value::as_str)
        .unwrap()
        .contains(r#"harness_call {"tool": "alpha_take_lock""#));
    h.finish();
}

/// The server keeps what each backend listed, under the disable list it
/// was started with, in `<data>/tools/<backend>.json` (`mh_core::offered`):
/// the hooks read it to leave out a tool switched off through its group.
#[test]
fn each_backends_offered_tools_are_saved_for_the_hooks() {
    let dir = scratch("offered");
    let (a, r, b) = three();
    let h = start_opts(cfg(), vec![], vec![a, r, b], data_opts(&dir));
    h.init();
    let names = h.tool_names(1);
    let data = dir.join("data");
    let c = cfg();
    for backend in ["alpha", "beta"] {
        let disabled = c.disabled_in(backend);
        wait_for("the offered-tools file", || {
            mh_core::offered::load(&data, backend, &disabled).is_some()
        });
        let saved = mh_core::offered::load(&data, backend, &disabled).unwrap();
        let listed: Vec<String> = names
            .iter()
            .filter(|n| n.starts_with(&format!("{backend}_")))
            .cloned()
            .collect();
        assert_eq!(saved, listed, "{backend}");
        assert!(data.join("tools").join(format!("{backend}.json")).is_file());
        // Saved under another disable list: not trusted.
        let other = vec!["something-else".to_string()];
        assert!(mh_core::offered::load(&data, backend, &other).is_none());
    }
    h.finish();
    let _ = std::fs::remove_dir_all(&dir);
}
