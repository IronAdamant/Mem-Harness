//! Integration tests for Mem-Harness v0.13.0 proxy additions:
//! - Contract 1 5-state `tool_ledger` in `harness_status`
//! - Contract 5 `verification_contract` cached from `chisel_diff_impact` and
//!   injected identically into `builder` and `critic` via `harness_template`
//! - `"listed_tools": "curated"` shortlist shrinking `tools/list` while
//!   activating `harness_call` for unlisted backend tools
//! - `routes[].do_not_use_for` + `route_to` honored by `harness_ask`

use mh_backend::{Backend, BackendStatus, CallError, CancelToken};
use mh_core::Config;
use mh_json::Value;
use mh_proxy::{serve_with_options, Options};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

type ReplyFn = Arc<dyn Fn(&str, &Value) -> Value + Send + Sync>;

struct StubBackend {
    name: String,
    version: String,
    tools: Vec<Value>,
    fail_start: Option<String>,
    reply_fn: Option<ReplyFn>,
}

impl Backend for StubBackend {
    fn name(&self) -> &str {
        &self.name
    }
    fn start(&self) -> Result<(), CallError> {
        match &self.fail_start {
            Some(e) => Err(CallError::Unavailable(e.clone())),
            None => Ok(()),
        }
    }
    fn status(&self) -> BackendStatus {
        BackendStatus {
            up: self.fail_start.is_none(),
            starts: 1,
            error: self.fail_start.clone(),
            server_info: self.fail_start.is_none().then(|| {
                Value::obj(vec![
                    ("name", Value::str(self.name.clone())),
                    ("version", Value::str(self.version.clone())),
                ])
            }),
            ..BackendStatus::default()
        }
    }
    fn list_tools(&self) -> Result<Vec<Value>, CallError> {
        self.start()?;
        Ok(self.tools.clone())
    }
    fn call_tool(
        &self,
        tool: &str,
        arguments: Value,
        _meta: Option<Value>,
        _token: &CancelToken,
    ) -> Result<Value, CallError> {
        self.start()?;
        if let Some(f) = &self.reply_fn {
            return Ok(f(tool, &arguments));
        }
        Ok(Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                (
                    "text",
                    Value::str(format!("{}:{tool}:{}", self.name, arguments.to_json())),
                ),
            ])]),
        )]))
    }
    fn shutdown(&self) {}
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

fn tool_def(name: &str, ro: bool) -> Value {
    mh_json::parse(&format!(
        r#"{{"name":"{name}","description":"tool {name}","inputSchema":{{"type":"object","properties":{{"x":{{"type":"string"}}}}}},"annotations":{{"readOnlyHint":{ro}}}}}"#
    ))
    .unwrap()
}

fn run_session(
    cfg: Config,
    backends: Vec<Arc<dyn Backend>>,
    reqs: &[&str],
    opts: Options,
) -> Vec<Value> {
    let mut to_srv = Pipe::default();
    let from_srv = Pipe::default();
    let srv_in = to_srv.clone();
    let srv_out = from_srv.clone();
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
        to_srv.write_all(req.as_bytes()).unwrap();
        to_srv.write_all(b"\n").unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap();
            assert!(n > 0, "server closed before answering {req}");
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

#[test]
fn status_emits_five_state_tool_ledger_and_template_shares_cached_contract() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("mh-s2-proxy-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut cfg = Config::builtin();
    cfg.brief.coordinator_non_ic = true;
    cfg.backends
        .retain(|b| b.name == "chisel" || b.name == "sigillum" || b.name == "relatum");
    for b in &mut cfg.backends {
        b.ready = None;
    }

    let chisel_reply: ReplyFn = Arc::new(|_, _| {
        let payload = r#"{"risk_tier":"R2","elevation_reasons":["auth file touched"],"verification_contract":{"risk_tier":"R2","elevation_reasons":["auth file touched"],"required_oracles":["cargo test","probatio_mutate_diff"],"critic_blocking_scope":{"enforce_full_sanitizer_matrix":true,"enforce_adversarial_gate_redteam":true,"enforce_zero_silent_p2":true,"max_remediation_cycles":2}}}"#;
        Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(payload)),
            ])]),
        )])
    });

    let backends: Vec<Arc<dyn Backend>> = vec![
        Arc::new(StubBackend {
            name: "chisel".into(),
            version: "0.28.0".into(),
            tools: vec![tool_def("diff_impact", true)],
            fail_start: None,
            reply_fn: Some(chisel_reply),
        }),
        Arc::new(StubBackend {
            name: "sigillum".into(),
            version: "0.4.0".into(),
            tools: vec![tool_def("hash", true)],
            fail_start: Some("program not found on PATH".into()),
            reply_fn: None,
        }),
        Arc::new(StubBackend {
            name: "relatum".into(),
            version: "1.8.0".into(),
            tools: vec![tool_def("get", true)],
            fail_start: None,
            reply_fn: None,
        }),
    ];

    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_status","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"chisel_diff_impact","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"harness_template","arguments":{"kind":"builder","domain_packs":["r-5#rust"]}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"harness_template","arguments":{"kind":"critic","domain_packs":["r-5#rust"]}}}"#,
    ];

    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(dir.clone());
    opts.data_dir = Some(dir.join("_harness"));

    let replies = run_session(cfg, backends, &reqs, opts);
    let by_id = |id: i64| -> &Value {
        replies
            .iter()
            .find(|r| r.get("id").and_then(Value::as_i64) == Some(id))
            .unwrap()
    };

    // 1. harness_status emits Contract 1 tool_ledger with PASS + NOT_INSTALLED.
    let status = mh_json::parse(&call_text(by_id(3))).unwrap();
    assert_eq!(
        status.get("coordinator_non_ic").and_then(Value::as_bool),
        Some(true)
    );
    let ledger = status
        .get("tool_ledger")
        .and_then(Value::as_array)
        .expect("tool_ledger array");
    assert_eq!(ledger.len(), 3);
    let find_status = |tool: &str| {
        ledger
            .iter()
            .find(|e| e.get("tool").and_then(Value::as_str) == Some(tool))
            .and_then(|e| e.get("status"))
            .and_then(Value::as_str)
    };
    assert_eq!(find_status("chisel"), Some("PASS"));
    assert_eq!(find_status("sigillum"), Some("NOT_INSTALLED"));

    // 2. Cached verification_contract from chisel_diff_impact injected identically into builder & critic.
    let builder_card = call_text(by_id(5));
    let critic_card = call_text(by_id(6));
    let vc_slice = |s: &str| -> String {
        let i = s.find("## Verification Contract (Chisel)").expect(s);
        s[i..].to_string()
    };
    assert_eq!(vc_slice(&builder_card), vc_slice(&critic_card));
    assert!(builder_card.contains("risk_tier: R2") && builder_card.contains("r-5#rust"));
    assert!(critic_card.contains("UNTRUSTED INPUT") && critic_card.contains("r-5#rust"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn curated_shortlist_shrinks_tools_list_and_routes_unlisted_via_harness_call() {
    let mut v = mh_json::parse(mh_core::config::DEFAULT_JSON).unwrap();
    v.set("listed_tools", Value::str("curated"));
    let mut cfg = Config::from_json(&v.to_json(), "curated-test").unwrap();
    cfg.backends
        .retain(|b| b.name == "chisel" || b.name == "sigillum");

    let backends: Vec<Arc<dyn Backend>> = vec![
        Arc::new(StubBackend {
            name: "chisel".into(),
            version: "0.28.0".into(),
            tools: vec![
                tool_def("diff_impact", true),
                tool_def("churn", true),
                tool_def("coupling", true),
                tool_def("stats", true),
            ],
            fail_start: None,
            reply_fn: None,
        }),
        Arc::new(StubBackend {
            name: "sigillum".into(),
            version: "0.4.0".into(),
            tools: vec![tool_def("hash", true), tool_def("verify", true)],
            fail_start: None,
            reply_fn: None,
        }),
    ];

    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"sigillum_hash","arguments":{"x":"hello"}}}}"#,
    ];

    let mut opts = Options::default();
    opts.retry_timer = false;
    let replies = run_session(cfg, backends, &reqs, opts);
    let by_id = |id: i64| -> &Value {
        replies
            .iter()
            .find(|r| r.get("id").and_then(Value::as_i64) == Some(id))
            .unwrap()
    };

    // tools/list contains chisel_diff_impact + harness_call, omits unlisted sigillum_hash & chisel_churn.
    let listed: Vec<String> = by_id(2)
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert!(
        listed.contains(&"chisel_diff_impact".to_string()),
        "{listed:?}"
    );
    assert!(listed.contains(&"harness_call".to_string()), "{listed:?}");
    assert!(!listed.contains(&"sigillum_hash".to_string()), "{listed:?}");
    assert!(!listed.contains(&"chisel_churn".to_string()), "{listed:?}");

    // harness_call invokes unlisted sigillum_hash live.
    let out = call_text(by_id(3));
    assert!(
        out.contains("sigillum:hash:") && out.contains("hello"),
        "{out}"
    );
}

#[test]
fn proxy_updates_mechanical_gates_for_trammel_and_chisel_calls() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("mh-s2-gates-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let data_dir = dir.join("_harness");
    let state_dir = dir.join("_state");

    let mut v = mh_json::parse(mh_core::config::DEFAULT_JSON).unwrap();
    v.set("listed_tools", Value::str("curated"));
    let mut cfg = Config::from_json(&v.to_json(), "proxy-gate-test").unwrap();
    cfg.backends
        .retain(|b| b.name == "trammel" || b.name == "chisel");
    for b in &mut cfg.backends {
        b.ready = None;
    }

    let trammel_reply: ReplyFn = Arc::new(|_, args| {
        let mode = args.get("mode").and_then(Value::as_str).unwrap_or("fail");
        let body = if mode == "pass" {
            r#"{"status":"completed","success":true,"summary":"PASS 1 test","tool_ledger":[{"tool":"cargo test","status":"PASS","evidence":"1 executed"}]}"#
        } else {
            r#"{"status":"failed","success":false,"summary":"FAIL cargo test","tool_ledger":[{"tool":"cargo test","status":"NOT_INSTALLED","evidence":"missing"}]}"#
        };
        Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(body)),
            ])]),
        )])
    });

    let chisel_reply: ReplyFn = Arc::new(|tool, args| {
        let body = if tool == "record_result" {
            let passed = args.get("passed").and_then(Value::as_bool).unwrap_or(false);
            format!(r#"{{"result":{{"test_id":"t1","passed":{passed},"recorded":true}}}}"#)
        } else {
            r##"{"result":{"risk_tier":"R2","suppressions":["#[ignore]"]}}"##.to_string()
        };
        Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(body)),
            ])]),
        )])
    });

    let backends: Vec<Arc<dyn Backend>> = vec![
        Arc::new(StubBackend {
            name: "trammel".into(),
            version: "4.7.0".into(),
            tools: vec![tool_def("verify_step", false)],
            fail_start: None,
            reply_fn: Some(trammel_reply),
        }),
        Arc::new(StubBackend {
            name: "chisel".into(),
            version: "0.28.0".into(),
            tools: vec![
                tool_def("record_result", false),
                tool_def("diff_impact", true),
            ],
            fail_start: None,
            reply_fn: Some(chisel_reply),
        }),
    ];

    let critic_req = mh_json::parse(
        r#"{"session_id":"s-proxy","tool_name":"Agent","tool_input":{"subagent_type":"critic"}}"#,
    )
    .unwrap();

    // 1. Proxied failing trammel_verify_step via harness_call sets .mechanical-gates.json red.
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(dir.clone());
    opts.data_dir = Some(data_dir.clone());
    let reqs_fail = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"trammel_verify_step","arguments":{"mode":"fail"}}}}"#,
    ];
    let _ = run_session(cfg.clone(), backends.clone(), &reqs_fail, opts.clone());
    let deny = mh_hooks::gates::check_dispatch_gate_in(
        &cfg,
        &dir,
        &state_dir,
        Some(&data_dir),
        &critic_req,
    )
    .expect("proxied failing trammel_verify_step must block critic");
    assert!(deny.contains("critic_invocations == 0"), "{deny}");

    // 2. Proxied passing trammel_verify_step via harness_call clears .mechanical-gates.json.
    let reqs_pass = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"trammel_verify_step","arguments":{"mode":"pass"}}}}"#,
    ];
    let _ = run_session(cfg.clone(), backends.clone(), &reqs_pass, opts.clone());
    assert!(
        mh_hooks::gates::check_dispatch_gate_in(
            &cfg,
            &dir,
            &state_dir,
            Some(&data_dir),
            &critic_req,
        )
        .is_none(),
        "proxied passing trammel_verify_step must clear gate"
    );

    // 3. Proxied chisel_record_result fail -> red, then pass -> green, then diff_impact suppression -> red.
    let reqs_chisel = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"chisel_record_result","arguments":{"passed":false}}}}"#,
    ];
    let _ = run_session(cfg.clone(), backends.clone(), &reqs_chisel, opts.clone());
    assert!(mh_hooks::gates::check_dispatch_gate_in(
        &cfg,
        &dir,
        &state_dir,
        Some(&data_dir),
        &critic_req,
    )
    .is_some());

    let reqs_chisel_ok = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"chisel_record_result","arguments":{"passed":true}}}}"#,
    ];
    let _ = run_session(cfg.clone(), backends.clone(), &reqs_chisel_ok, opts.clone());
    assert!(mh_hooks::gates::check_dispatch_gate_in(
        &cfg,
        &dir,
        &state_dir,
        Some(&data_dir),
        &critic_req,
    )
    .is_none());

    let reqs_supp = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"chisel_diff_impact","arguments":{}}}"#,
    ];
    let _ = run_session(cfg.clone(), backends, &reqs_supp, opts);
    assert!(mh_hooks::gates::check_dispatch_gate_in(
        &cfg,
        &dir,
        &state_dir,
        Some(&data_dir),
        &critic_req,
    )
    .is_some());

    let _ = std::fs::remove_dir_all(&dir);
}
