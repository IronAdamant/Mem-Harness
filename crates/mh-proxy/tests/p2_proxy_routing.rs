//! Pass #2 Adversarial QA proxy routing regression tests (`MH2-4`, `MH2-12a`).

use mh_backend::{Backend, BackendStatus, CallError, CancelToken};
use mh_core::Config;
use mh_json::Value;
use mh_proxy::{serve_with_options, Options, PoolFactory};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

type ReplyFn = Arc<dyn Fn(&str, &Value) -> Value + Send + Sync>;

struct StubBackend {
    name: String,
    tools: Vec<Value>,
    up: Mutex<bool>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    reply_fn: ReplyFn,
}

impl StubBackend {
    fn new(name: &str, tools: Vec<Value>, reply_fn: ReplyFn) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            tools,
            up: Mutex::new(false),
            calls: Arc::new(Mutex::new(Vec::new())),
            reply_fn,
        })
    }
}

impl Backend for StubBackend {
    fn name(&self) -> &str {
        &self.name
    }
    fn start(&self) -> Result<(), CallError> {
        *self.up.lock().unwrap() = true;
        Ok(())
    }
    fn status(&self) -> BackendStatus {
        BackendStatus {
            up: *self.up.lock().unwrap(),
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
        Ok((self.reply_fn)(tool, &arguments))
    }
    fn shutdown(&self) {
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

fn tool_def(name: &str) -> Value {
    Value::obj(vec![
        ("name", Value::str(name)),
        ("description", Value::str(name)),
        (
            "inputSchema",
            Value::obj(vec![("type", Value::str("object"))]),
        ),
    ])
}

fn text_reply(text: &str) -> Value {
    Value::obj(vec![(
        "content",
        Value::Array(vec![Value::obj(vec![
            ("type", Value::str("text")),
            ("text", Value::str(text)),
        ])]),
    )])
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

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!("mh-p2-rt-{}-{tag}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let ok = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "git {args:?} failed");
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "qa@example.com"]);
    run(&["config", "user.name", "QA"]);
    std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
    run(&["add", "a.rs"]);
    run(&["commit", "-q", "-m", "c1"]);
    std::fs::write(dir.join("a.rs"), "#[allow(dead_code)]\nfn a() {}\n").unwrap();
    run(&["add", "a.rs"]);
    run(&["commit", "-q", "-m", "c2"]);
}

fn run_session(
    cfg: Config,
    backends: Vec<Arc<dyn Backend>>,
    reqs: &[String],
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
    let mut replies = Vec::with_capacity(reqs.len());
    for req in reqs {
        to_srv.write_all(req.as_bytes()).unwrap();
        to_srv.write_all(b"\n").unwrap();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0, "closed early");
            let v = mh_json::parse(line.trim()).unwrap();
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

fn red_chisel_reply() -> Value {
    text_reply(
        r##"{"verdict":"red","suppressions":[{"file":"a.rs","line":1,"kind":"allow","text":"#[allow(dead_code)]"}],"verification_contract":{"risk_tier":"R2","elevation_reasons":["auth"],"required_oracles":["cargo test"]}}"##,
    )
}

#[test]
fn mh2_4_multi_repo_routing_isolates_verdicts_contracts_and_seals() {
    let base = tmp_dir("mh2-4");
    let repo_a = base.join("repo-a");
    let repo_b = base.join("repo-b");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();
    init_git_repo(&repo_a);
    init_git_repo(&repo_b);

    let harness_a = mh_core::inbox::harness_dir(&repo_a).unwrap();
    let harness_b = mh_core::inbox::harness_dir(&repo_b).unwrap();
    let _ = std::fs::remove_dir_all(&harness_a);
    let _ = std::fs::remove_dir_all(&harness_b);

    let mut cfg = Config::builtin();
    cfg.backends
        .retain(|b| matches!(b.name.as_str(), "chisel" | "libellus" | "hub"));
    for b in &mut cfg.backends {
        b.ready = None;
    }

    let primary_hub = StubBackend::new(
        "hub",
        vec![tool_def("seal_put")],
        Arc::new(|_, _| text_reply(r#"{"ok":true}"#)),
    );
    let primary_chisel = StubBackend::new(
        "chisel",
        vec![tool_def("diff_impact"), tool_def("job_status")],
        Arc::new(|_, _| text_reply(r#"{"ok":true}"#)),
    );
    let primary_libellus = StubBackend::new(
        "libellus",
        vec![tool_def("note")],
        Arc::new(|_, _| text_reply(r#"{"ok":true}"#)),
    );

    let routed_hub_seals = Arc::new(AtomicU32::new(0));
    let routed_hub_seals_c = routed_hub_seals.clone();
    let factory = PoolFactory(Arc::new(move |_, _root, bname, _| {
        let b: Arc<dyn Backend> = match bname {
            "chisel" => StubBackend::new(
                "chisel",
                vec![tool_def("diff_impact"), tool_def("job_status")],
                Arc::new(|_, _| red_chisel_reply()),
            ),
            "libellus" => StubBackend::new(
                "libellus",
                vec![tool_def("note")],
                Arc::new(|_, _| {
                    text_reply(
                        r#"{"id":"n1","agent":"main","status":"open","ref":"libellus:main/n1","stamp":"sha256:abc"}"#,
                    )
                }),
            ),
            "hub" => {
                let seals = routed_hub_seals_c.clone();
                StubBackend::new(
                    "hub",
                    vec![tool_def("seal_put")],
                    Arc::new(move |tool, _| {
                        if tool == "seal_put" {
                            seals.fetch_add(1, Ordering::SeqCst);
                        }
                        text_reply(r#"{"ok":true}"#)
                    }),
                )
            }
            other => return Err(format!("unexpected backend {other}")),
        };
        Ok(b)
    }));

    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(repo_a.clone());
    opts.data_dir = Some(harness_a.clone());
    opts.job_poll = Duration::from_millis(10);
    opts.dynamic_factory = Some(factory.clone());

    let repo_b_s = repo_b.to_string_lossy().replace('\\', "/");
    let reqs = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#.to_string(),
        format!(r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"chisel_diff_impact","arguments":{{"ref":"HEAD~1","project_root":"{repo_b_s}"}}}}}}"#),
        format!(r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"libellus_note","arguments":{{"agent":"main","title":"t","body":"b","project_root":"{repo_b_s}"}}}}}}"#),
    ];
    let _ = run_session(
        cfg.clone(),
        vec![
            primary_chisel.clone(),
            primary_libellus.clone(),
            primary_hub.clone(),
        ],
        &reqs,
        opts,
    );

    assert!(harness_b.join("verification_contract.json").is_file());
    assert!(
        harness_b.join("gate/verdicts").is_dir()
            && std::fs::read_dir(harness_b.join("gate/verdicts"))
                .unwrap()
                .next()
                .is_some()
    );
    assert!(harness_b.join("gate/news").is_file());
    assert!(!harness_a.join("verification_contract.json").exists());
    assert!(!harness_a.join("gate/verdicts").exists());
    assert!(!harness_a.join("gate/news").exists());
    assert!(routed_hub_seals.load(Ordering::SeqCst) >= 1);
    assert!(primary_hub.calls.lock().unwrap().is_empty());

    // Started from $HOME (`project: None, data_dir: None`) must still persist into repo-b.
    let _ = std::fs::remove_dir_all(&harness_b);
    let mut home_opts = Options::default();
    home_opts.retry_timer = false;
    home_opts.project = None;
    home_opts.data_dir = None;
    home_opts.require_project_root = true;
    home_opts.dynamic_factory = Some(factory);
    let home_reqs = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#.to_string(),
        format!(r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"chisel_diff_impact","arguments":{{"ref":"HEAD~1","project_root":"{repo_b_s}"}}}}}}"#),
    ];
    let _ = run_session(
        cfg,
        vec![primary_chisel, primary_libellus, primary_hub],
        &home_reqs,
        home_opts,
    );
    assert!(
        harness_b.join("verification_contract.json").is_file()
            && harness_b.join("gate/verdicts").is_dir()
            && harness_b.join("gate/news").is_file()
    );

    let _ = std::fs::remove_dir_all(&harness_a);
    let _ = std::fs::remove_dir_all(&harness_b);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn mh2_12a_harness_template_routes_project_root_and_exposes_schema() {
    let base = tmp_dir("mh2-12a");
    let repo_a = base.join("repo-a");
    let repo_b = base.join("repo-b");
    std::fs::create_dir_all(repo_a.join(".git")).unwrap();
    std::fs::create_dir_all(repo_a.join(".swarmwork")).unwrap();
    std::fs::write(
        repo_a.join(".swarmwork/verification_contract.json"),
        r#"{"risk_tier":"R0","elevation_reasons":["ra-primary-only"],"required_oracles":["ra-oracle"]}"#,
    )
    .unwrap();
    std::fs::create_dir_all(repo_b.join(".git")).unwrap();
    std::fs::create_dir_all(repo_b.join(".swarmwork")).unwrap();
    std::fs::write(
        repo_b.join(".swarmwork/verification_contract.json"),
        r#"{"risk_tier":"R2","elevation_reasons":["rb-secret-tier"],"required_oracles":["rb-oracle"]}"#,
    )
    .unwrap();

    let mut cfg = Config::builtin();
    cfg.backends.clear();
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(repo_a);

    let reqs = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#.to_string(),
        Value::obj(vec![
            ("jsonrpc", Value::str("2.0")),
            ("id", Value::int(3)),
            ("method", Value::str("tools/call")),
            (
                "params",
                Value::obj(vec![
                    ("name", Value::str("harness_template")),
                    (
                        "arguments",
                        Value::obj(vec![
                            ("kind", Value::str("builder")),
                            ("project_root", Value::str(repo_b.to_string_lossy())),
                        ]),
                    ),
                ]),
            ),
        ])
        .to_json(),
    ];
    let replies = run_session(cfg, vec![], &reqs, opts);

    let tools = replies[1]
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
        .unwrap();
    let tpl_def = tools
        .iter()
        .find(|t| t.get("name").and_then(Value::as_str) == Some("harness_template"))
        .unwrap();
    let props = tpl_def
        .get("inputSchema")
        .and_then(|s| s.get("properties"))
        .unwrap();
    assert!(props.get("project_root").is_some());
    // C1-RT-6: allow_home_root is strictly operator-controlled (CLI/env), never an MCP arg.
    assert!(props.get("allow_home_root").is_none());

    let tpl_text = call_text(&replies[2]);
    assert!(
        tpl_text.contains("rb-secret-tier")
            && tpl_text.contains("rb-oracle")
            && !tpl_text.contains("ra-primary-only"),
        "MH2-12(a) harness_template must load repo-b's verification_contract (not repo-a): {tpl_text}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
