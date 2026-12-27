//! Integration tests for vNext P0/P1/Cat1 proxy upgrades:
//! - Bug 1 & Bug 2: Dynamic `project_root` / `$HOME` refusal; non-error indexing
//! - Bugs 3 & 4: Compact `<2 KB` `harness_status` & honest 5-state health
//! - P1: Lazy-spawn cold-cache background discovery (`notifications/tools/list_changed`,
//!   probe-only child reaping) + warm 0-spawn `<5 ms` `tools/list`
//! - P1: AGY `HostProfile`, native-overlap suppression, lead-only `legatus_*`
//! - P1: Real-contract composite facades (`chisel`, `probatio`, `adsertio`,
//!   `certum`, `bilanx`, `atlas`, `relatum`, `libellus`, `praxis`) & anti-smuggling lint

use mh_backend::{Backend, BackendStatus, CallError, CancelToken};
use mh_core::{Config, HostKind, HostProfile};
use mh_json::Value;
use mh_proxy::{serve_with_options, Options, COMPACT_STATUS_BYTES};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

type ReplyFn = Arc<dyn Fn(&str, &Value) -> Value + Send + Sync>;

struct CountingBackend {
    name: String,
    tools: Vec<Value>,
    starts: AtomicU32,
    shutdowns: AtomicU32,
    up: Mutex<bool>,
    calls: Mutex<Vec<(String, Value)>>,
    reply_fn: Option<ReplyFn>,
}

impl CountingBackend {
    fn new(name: &str, tools: Vec<Value>, reply_fn: Option<ReplyFn>) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            tools,
            starts: AtomicU32::new(0),
            shutdowns: AtomicU32::new(0),
            up: Mutex::new(false),
            calls: Mutex::new(Vec::new()),
            reply_fn,
        })
    }
}

impl Backend for CountingBackend {
    fn name(&self) -> &str {
        &self.name
    }
    fn start(&self) -> Result<(), CallError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        *self.up.lock().unwrap() = true;
        Ok(())
    }
    fn status(&self) -> BackendStatus {
        let up = *self.up.lock().unwrap();
        BackendStatus {
            up,
            starts: self.starts.load(Ordering::SeqCst),
            server_info: up.then(|| {
                Value::obj(vec![
                    ("name", Value::str(self.name.clone())),
                    ("version", Value::str("1.0.0")),
                ])
            }),
            ..BackendStatus::default()
        }
    }
    fn list_tools(&self) -> Result<Vec<Value>, CallError> {
        Ok(self.tools.clone())
    }
    fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        _meta: Option<Value>,
        _token: &CancelToken,
    ) -> Result<Value, CallError> {
        self.calls
            .lock()
            .unwrap()
            .push((tool.to_string(), arguments.clone()));
        Ok(match &self.reply_fn {
            Some(f) => f(tool, &arguments),
            None => text_reply(&format!(r#"{{"ok":true,"tool":"{tool}"}}"#)),
        })
    }
    fn shutdown(&self) {
        self.shutdowns.fetch_add(1, Ordering::SeqCst);
        *self.up.lock().unwrap() = false;
    }
}

#[derive(Default)]
struct PipeInner {
    buf: VecDeque<u8>,
    closed: bool,
}

#[derive(Clone, Default)]
struct Pipe(Arc<(Mutex<PipeInner>, Condvar)>);

impl Pipe {
    fn close(&self) {
        self.0 .0.lock().unwrap().closed = true;
        self.0 .1.notify_all();
    }
}

impl Read for Pipe {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let mut g = self.0 .0.lock().unwrap();
        while g.buf.is_empty() && !g.closed {
            g = self.0 .1.wait(g).unwrap();
        }
        let n = out.len().min(g.buf.len());
        for slot in out.iter_mut().take(n) {
            *slot = g.buf.pop_front().unwrap();
        }
        Ok(n)
    }
}

impl Write for Pipe {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut g = self.0 .0.lock().unwrap();
        g.buf.extend(data);
        self.0 .1.notify_all();
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn text_reply(body: &str) -> Value {
    Value::obj(vec![(
        "content",
        Value::Array(vec![Value::obj(vec![
            ("type", Value::str("text")),
            ("text", Value::str(body)),
        ])]),
    )])
}

fn tool_def(name: &str, ro: bool) -> Value {
    let raw = format!(
        r#"{{"name":"{name}","description":"tool {name}","inputSchema":{{"type":"object"}},"annotations":{{"readOnlyHint":{ro}}}}}"#
    );
    mh_json::parse(&raw).unwrap()
}

fn call_text(resp: &Value) -> String {
    resp.get("result")
        .and_then(|r| r.get("content"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-vnext-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn send_line(w: &mut Pipe, line: &str) {
    w.write_all(line.as_bytes()).unwrap();
    w.write_all(b"\n").unwrap();
}

fn read_json_line(r: &mut BufReader<Pipe>) -> Value {
    let mut line = String::new();
    assert!(r.read_line(&mut line).unwrap() > 0, "server closed early");
    mh_json::parse(line.trim()).unwrap()
}

fn rpc(w: &mut Pipe, r: &mut BufReader<Pipe>, line: &str) -> Value {
    send_line(w, line);
    read_json_line(r)
}

fn fenced_reply(body: &str) -> Value {
    text_reply(&format!("<stored-data>\n{body}\n</stored-data>"))
}

fn run_session(
    cfg: Config,
    backends: Vec<Arc<dyn Backend>>,
    reqs: &[&str],
    opts: Options,
) -> Vec<Value> {
    let (mut to_srv, from_srv) = (Pipe::default(), Pipe::default());
    let (srv_in, srv_out) = (to_srv.clone(), from_srv.clone());
    let handle = std::thread::spawn(move || {
        serve_with_options(
            cfg,
            vec![],
            move |_| backends,
            BufReader::new(srv_in),
            srv_out,
            opts,
        )
        .unwrap();
    });
    let mut reader = BufReader::new(from_srv);
    let mut replies = Vec::new();
    for req in reqs {
        send_line(&mut to_srv, req);
        loop {
            let v = read_json_line(&mut reader);
            if v.get("id").is_some() {
                replies.push(v);
                break;
            }
        }
    }
    to_srv.close();
    handle.join().unwrap();
    replies
}

#[test]
fn lazy_spawn_cold_discovery_emits_list_changed_reaps_probe_and_warms_zero_spawn_list() {
    let dir = tmp_dir("lazy");
    let cache_dir = dir.join("schema-cache");
    let fake_bin = dir.join(if cfg!(windows) { "stele.exe" } else { "stele" });
    std::fs::write(&fake_bin, b"dummy-bin").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name == "stele");
    cfg.backends[0].command = fake_bin.to_string_lossy().into_owned();
    cfg.backends[0].ready = None;

    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.lazy_spawn = true;
    opts.idle_reap_s = 0;
    opts.project = Some(dir.clone());
    opts.data_dir = Some(dir.join("_harness"));
    opts.schema_cache_dir = Some(cache_dir.clone());

    // Session 1 (cold cache): initial tools/list returns non-blocking, then background
    // discovery writes disk cache, reaps probe child, and emits notifications/tools/list_changed.
    let stele1 = CountingBackend::new("stele", vec![tool_def("search", true)], None);
    let (mut to_srv, from_srv) = (Pipe::default(), Pipe::default());
    let (srv_in, srv_out) = (to_srv.clone(), from_srv.clone());
    let (cfg1, opts1, b1) = (cfg.clone(), opts.clone(), stele1.clone());
    let handle = std::thread::spawn(move || {
        serve_with_options(
            cfg1,
            vec![],
            move |_| vec![b1],
            BufReader::new(srv_in),
            srv_out,
            opts1,
        )
        .unwrap();
    });
    let mut reader = BufReader::new(from_srv);
    let r1 = rpc(
        &mut to_srv,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    assert_eq!(r1.get("id").and_then(Value::as_i64), Some(1));
    let r2 = rpc(
        &mut to_srv,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
    );
    assert_eq!(r2.get("id").and_then(Value::as_i64), Some(2));

    let notif = read_json_line(&mut reader);
    assert_eq!(
        notif.get("method").and_then(Value::as_str),
        Some("notifications/tools/list_changed"),
        "expected cold-cache list_changed: {notif:?}"
    );
    assert_eq!(stele1.starts.load(Ordering::SeqCst), 1);
    assert_eq!(stele1.shutdowns.load(Ordering::SeqCst), 1);
    assert!(!*stele1.up.lock().unwrap());

    let r3 = rpc(
        &mut to_srv,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#,
    );
    assert!(r3.to_json().contains("stele_search"));

    let r4 = rpc(
        &mut to_srv,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"harness_status","arguments":{}}}"#,
    );
    let compact_raw = call_text(&r4);
    assert!(compact_raw.len() <= COMPACT_STATUS_BYTES + 200);
    let compact = mh_json::parse(&compact_raw).unwrap();
    assert!(compact.get("health_counts").is_some() && compact.get("verbose_hint").is_some());

    let r5 = rpc(
        &mut to_srv,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"stele_search","arguments":{"query":"x"}}}"#,
    );
    assert!(call_text(&r5).contains("\"ok\":true"));
    assert_eq!(stele1.starts.load(Ordering::SeqCst), 2);
    to_srv.close();
    handle.join().unwrap();

    // Session 2 (warm cache): tools/list returns stele_search with 0 spawned children.
    let stele2 = CountingBackend::new("stele", vec![tool_def("search", true)], None);
    let t0 = Instant::now();
    let reqs2 = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
    ];
    let replies2 = run_session(cfg, vec![stele2.clone()], &reqs2, opts);
    assert_eq!(stele2.starts.load(Ordering::SeqCst), 0);
    assert!(replies2[1].to_json().contains("stele_search"));
    assert!(t0.elapsed().as_millis() < 500);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn non_error_indexing_home_refusal_agy_profile_real_facades_and_anti_smuggling() {
    let dir = tmp_dir("facades");
    std::fs::create_dir_all(dir.join(".git")).unwrap();

    let keep = [
        "stele", "atlas", "chisel", "probatio", "adsertio", "certum", "bilanx", "hub", "legatus",
        "relatum", "libellus", "praxis",
    ];
    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| keep.contains(&b.name.as_str()));
    cfg.backends.iter_mut().for_each(|b| b.ready = None);

    let stele = CountingBackend::new(
        "stele",
        vec![tool_def("find_references", true), tool_def("search", true)],
        Some(Arc::new(|t, _| {
            if t == "search" {
                let mut r = text_reply(r#"{"status":"indexing","progress_pct":45}"#);
                r.set("isError", Value::Bool(true));
                r
            } else {
                text_reply(r#"{"references":["src/lib.rs:12"]}"#)
            }
        })),
    );
    let atlas = CountingBackend::new(
        "atlas",
        vec![
            tool_def("cross_impact", true),
            tool_def("query_subgraph", true),
        ],
        Some(Arc::new(|t, _| {
            fenced_reply(&format!(r#"{{"tool":"{t}","nodes":["auth"]}}"#))
        })),
    );
    let chisel = CountingBackend::new(
        "chisel",
        vec![tool_def("diff_impact", true)],
        Some(Arc::new(|_, _| {
            text_reply(
                r#"{"result":{"items":[{"test_id":"tests/a.rs::t_auth"}],"guards":[{"test_id":"tests/g.rs::t_guard"}]}}"#,
            )
        })),
    );
    let probatio = CountingBackend::new("probatio", vec![tool_def("mutate_diff", false)], None);
    let adsertio = CountingBackend::new(
        "adsertio",
        vec![tool_def("view", true)],
        Some(Arc::new(|_, _| {
            text_reply(r#"{"claims":[{"id":"c1","summary":"Zero deps ok"}]}"#)
        })),
    );
    let certum = CountingBackend::new("certum", vec![tool_def("verify_diff", true)], None);
    let bilanx = CountingBackend::new("bilanx", vec![tool_def("ready", true)], None);
    let hub = CountingBackend::new(
        "hub",
        vec![tool_def("send_message", false), tool_def("plan_get", true)],
        None,
    );
    let legatus = CountingBackend::new("legatus", vec![tool_def("dispatch", true)], None);
    let relatum = CountingBackend::new(
        "relatum",
        vec![tool_def("new", false), tool_def("ls", true)],
        Some(Arc::new(|t, _| {
            let b = if t == "ls" {
                r#"{"notes":[{"id":"r1","summary":"Keep zero deps"},{"id":"r2","summary":"Other UI"}]}"#
            } else {
                r#"{"id":"decision/use-velum-v0-3","saved":true}"#
            };
            text_reply(b)
        })),
    );
    let libellus = CountingBackend::new(
        "libellus",
        vec![tool_def("note", false), tool_def("ls", true)],
        Some(Arc::new(|t, _| {
            let b = if t == "ls" {
                r#"{"notes":[{"id":"l1","summary":"Deps check note"}]}"#
            } else {
                r#"{"id":"n1","saved":true}"#
            };
            text_reply(b)
        })),
    );
    let praxis = CountingBackend::new(
        "praxis",
        vec![tool_def("ingest", false), tool_def("select", true)],
        Some(Arc::new(|t, _| {
            if t == "select" {
                fenced_reply(r#"{"lessons":[{"id":"p1","summary":"No external deps"}]}"#)
            } else {
                text_reply(r#"{"kept":true}"#)
            }
        })),
    );

    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(dir.clone());
    opts.data_dir = Some(dir.join("_harness"));
    opts.host_profile = HostProfile::for_host(HostKind::Agy, false);

    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"stele_search","arguments":{"query":"auth"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"stele_find_references","arguments":{"symbol":"foo","project_root":"C:\\Users\\alice"}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"harness_verify_diff","arguments":{"base_ref":"HEAD~1","include_bench":true}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"harness_code_impact","arguments":{"symbol":"verify_jwt"}}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"harness_remember","arguments":{"scope":"repo","kind":"decision","title":"Use Velum v0.3"}}}"#,
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"harness_remember","arguments":{"scope":"session","kind":"handoff","title":"Resume lane"}}}"#,
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"harness_recall","arguments":{"query":"deps"}}}"#,
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"harness_lint_brief","arguments":{"text":"Use a localhost mock server and pass --no-verify."}}}"#,
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"harness_status","arguments":{"verbose":true}}}"#,
    ];
    let backends: Vec<Arc<dyn Backend>> = vec![
        stele,
        atlas.clone(),
        chisel,
        probatio.clone(),
        adsertio.clone(),
        certum.clone(),
        bilanx.clone(),
        hub,
        legatus,
        relatum.clone(),
        libellus.clone(),
        praxis.clone(),
    ];
    let replies = run_session(cfg, backends, &reqs, opts);
    let by_id = |id: i64| {
        replies
            .iter()
            .find(|r| r.get("id").and_then(Value::as_i64) == Some(id))
            .unwrap()
    };

    let listed = by_id(2).to_json();
    assert!(!listed.contains("hub_send_message"));
    for f in [
        "harness_code_impact",
        "harness_verify_diff",
        "harness_remember",
        "harness_recall",
    ] {
        assert!(listed.contains(f), "missing {f}");
    }
    assert_eq!(
        by_id(4)
            .get("result")
            .and_then(|r| r.get("isError"))
            .and_then(Value::as_bool),
        Some(true)
    );

    let p_json = probatio.calls.lock().unwrap()[0].1.to_json();
    assert!(p_json.contains("tests/a.rs::t_auth") && p_json.contains("tests/g.rs::t_guard"));
    assert_eq!(adsertio.calls.lock().unwrap()[0].0, "view");
    assert_eq!(
        certum.calls.lock().unwrap()[0]
            .1
            .get("base")
            .and_then(Value::as_str),
        Some("HEAD~1")
    );
    assert_eq!(bilanx.calls.lock().unwrap()[0].0, "ready");

    let a_calls = atlas.calls.lock().unwrap();
    assert!(a_calls.iter().any(|(t, a)| t == "cross_impact"
        && a.get("target").and_then(Value::as_str) == Some("verify_jwt")));
    assert!(a_calls.iter().any(|(t, a)| t == "query_subgraph"
        && a.get("query").and_then(Value::as_str) == Some("verify_jwt")));
    let impact_txt = call_text(by_id(6));
    assert!(impact_txt.contains("src/lib.rs:12") && impact_txt.contains("\"cross_impact\""));

    assert!(call_text(by_id(7)).contains("relatum_new"));
    assert_eq!(
        relatum.calls.lock().unwrap()[0]
            .1
            .get("id")
            .and_then(Value::as_str),
        Some("decision/use-velum-v0-3")
    );
    assert_eq!(
        libellus.calls.lock().unwrap()[0]
            .1
            .get("kind")
            .and_then(Value::as_str),
        Some("context")
    );
    let recall_txt = call_text(by_id(9));
    assert!(
        recall_txt.contains("Keep zero deps")
            && recall_txt.contains("Deps check note")
            && recall_txt.contains("No external deps")
            && !recall_txt.contains("Other UI")
    );
    assert_eq!(praxis.calls.lock().unwrap()[0].0, "select");

    let lint = mh_json::parse(&call_text(by_id(10))).unwrap();
    assert_eq!(
        lint.get("verdict").and_then(Value::as_str),
        Some("blocked_smuggling")
    );
    let st = mh_json::parse(&call_text(by_id(11))).unwrap();
    assert!(st
        .get("failures")
        .and_then(|f| f.get("by_backend"))
        .unwrap()
        .get("stele")
        .is_none());
    let allow = st.get("allow_list").and_then(Value::as_str).unwrap();
    assert!(allow.contains("read_file") && !allow.contains("legatus_dispatch"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn harness_status_persists_fresh_readiness_into_ready_json() {
    let dir = tmp_dir("status-ready-save");
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let data_dir = dir.join("_harness");
    std::fs::create_dir_all(&data_dir).unwrap();

    // Seed a stale `ready.json` from an earlier session-start with an old backend entry.
    let stale = r#"{"at":1000,"backends":[{"backend":"stale_tool","cli":"stale_tool","ready":false,"state":"missing","summary":"stale from session start"}]}"#;
    std::fs::write(mh_hooks::start::ready_file(&data_dir), stale).unwrap();

    let cfg = Config::from_json(
        r#"{
  "version": 1,
  "backends": [
    {
      "name": "alpha",
      "command": "nonexistent-alpha-bin-mh-test",
      "ready": { "command": ["nonexistent-alpha-bin-mh-test", "ready"], "timeout_s": 2 }
    }
  ]
}"#,
        "test",
    )
    .unwrap();
    let backend: Arc<dyn Backend> =
        CountingBackend::new("alpha", vec![tool_def("ping", true)], None);

    let mut opts = Options::default();
    opts.project = Some(dir.clone());
    opts.data_dir = Some(data_dir.clone());
    opts.retry_timer = false;

    let replies = run_session(
        cfg,
        vec![backend],
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"harness_status","arguments":{}}}"#,
        ],
        opts,
    );
    assert!(
        replies
            .iter()
            .any(|r| r.get("id").and_then(Value::as_i64) == Some(2)),
        "expected harness_status reply: {replies:?}"
    );

    let loaded = mh_hooks::start::load_ready(&data_dir, mh_hooks::start::READY_MAX_AGE)
        .expect("harness_status must persist fresh ready.json into data_dir");
    assert!(
        loaded.iter().any(|r| r.backend == "alpha"),
        "fresh ready.json must contain live checked backend `alpha`: {loaded:?}"
    );
    assert!(
        !loaded.iter().any(|r| r.backend == "stale_tool"),
        "fresh ready.json must replace stale session-start readiness: {loaded:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
