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
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_status","arguments":{"verbose":true}}}"#,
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

    // 1. harness_status emits Contract 1 tool_ledger with NOT_RUN (readiness unknown, Finding 14) + NOT_INSTALLED.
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
    assert_eq!(find_status("chisel"), Some("NOT_RUN"));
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
fn proxy_records_per_diff_verdict_for_chisel_diff_impact_and_exposes_gate_in_status() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("mh-s2-gates-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(dir.join("a.rs"), "fn f() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "base"]);
    let base = git(&["rev-parse", "HEAD"]);
    std::fs::write(dir.join("a.rs"), "#[ignore]\nfn f() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "add-skip"]);
    let head = git(&["rev-parse", "HEAD"]);

    let data_dir = dir.join("_harness");
    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name == "chisel");
    for b in &mut cfg.backends {
        b.ready = None;
    }

    let base_c = base.clone();
    let head_c = head.clone();
    let dir_c = dir.to_string_lossy().replace('\\', "/");
    let chisel_reply: ReplyFn = Arc::new(move |_, _| {
        let body = format!(
            r##"{{"checkout":"{dir_c}","base_ref":"{base_c}","head":"{head_c}","suppressions":[{{"file":"a.rs","line":1,"kind":"test_skip","text":"#[ignore]"}}]}}"##
        );
        Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(body)),
            ])]),
        )])
    });

    let backends: Vec<Arc<dyn Backend>> = vec![Arc::new(StubBackend {
        name: "chisel".into(),
        version: "0.29.0".into(),
        tools: vec![tool_def("diff_impact", true)],
        fail_start: None,
        reply_fn: Some(chisel_reply),
    })];

    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"chisel_diff_impact","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"harness_status","arguments":{"verbose":true}}}"#,
    ];
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(dir.clone());
    opts.data_dir = Some(data_dir.clone());
    let replies = run_session(cfg.clone(), backends, &reqs, opts);

    // harness_status shows the red verdict under `gate.red`.
    let status_reply = replies
        .iter()
        .find(|r| r.get("id").and_then(Value::as_i64) == Some(4))
        .unwrap();
    let status = mh_json::parse(&call_text(status_reply)).unwrap();
    let red = status
        .get("gate")
        .and_then(|g| g.get("red"))
        .and_then(Value::as_array)
        .expect("gate.red array");
    assert_eq!(red.len(), 1, "{status:?}");
    assert!(red[0].as_str().unwrap().contains("a.rs:1"), "{red:?}");

    // Dispatching a critic on that named diff is blocked with evidence (no fake critic_invocations).
    let critic_on_diff = mh_json::parse(&format!(
        r#"{{"session_id":"s1","tool_name":"Agent","tool_input":{{"subagent_type":"critic","prompt":"Review {base}..{head}"}}}}"#
    ))
    .unwrap();
    let deny = mh_hooks::gates::check_dispatch_gate_in(
        &cfg,
        &dir,
        Some(&data_dir),
        &critic_on_diff,
        1_700_000_000,
        &mh_hooks::run_command,
    )
    .expect("red diff must block its reviewer");
    assert!(
        deny.contains("a.rs:1") && !deny.contains("critic_invocations"),
        "{deny}"
    );

    // A critic with NO diff range in its prompt is NOT stopped.
    let critic_no_diff = mh_json::parse(
        r#"{"session_id":"s1","tool_name":"Agent","tool_input":{"subagent_type":"critic","prompt":"Review the design document"}}"#,
    )
    .unwrap();
    assert!(mh_hooks::gates::check_dispatch_gate_in(
        &cfg,
        &dir,
        Some(&data_dir),
        &critic_no_diff,
        1_700_000_000,
        &mh_hooks::run_command,
    )
    .is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn proxy_preserves_chisel_diff_impact_args_validates_harness_call_and_coerces_anyof_arrays() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("mh-p2-proxy-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let main_repo = root.join("main-repo");
    let wt_a = root.join("wt-a");
    let data_dir = root.join("data");
    std::fs::create_dir_all(&main_repo).unwrap();

    let git = |cwd: &std::path::Path, args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&main_repo, &["init"]);
    git(&main_repo, &["config", "user.email", "t@t"]);
    git(&main_repo, &["config", "user.name", "t"]);
    std::fs::write(main_repo.join("a.rs"), "fn a() {}\n").unwrap();
    git(&main_repo, &["add", "."]);
    git(&main_repo, &["commit", "-m", "base"]);
    let base = git(&main_repo, &["rev-parse", "HEAD"]);

    let wt_s = wt_a.to_string_lossy().replace('\\', "/");
    git(&main_repo, &["worktree", "add", "-b", "lane-a", &wt_s]);
    std::fs::write(wt_a.join("a.rs"), "#[ignore]\n#[test]\nfn a() {}\n").unwrap();
    git(&wt_a, &["add", "."]);
    git(&wt_a, &["commit", "-m", "add ignore"]);

    let mut cfg = Config::builtin();
    cfg.listed_tools = Some(vec!["chisel_diff_impact".into()]);
    cfg.backends
        .retain(|b| b.name == "chisel" || b.name == "relatum");
    for b in &mut cfg.backends {
        b.ready = None;
    }

    // Chisel 0.28-style reply that omits `checkout` and `base_ref` and relies on `arguments`.
    let chisel_reply: ReplyFn = Arc::new(|_, _| {
        let body = r##"{"suppressions":[{"file":"a.rs","line":1,"kind":"test_skip","text":"#[ignore]"}]}"##;
        Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str(body)),
            ])]),
        )])
    });
    let relatum_seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_c = relatum_seen.clone();
    let relatum_reply: ReplyFn = Arc::new(move |_, args| {
        seen_c.lock().unwrap().push(args.clone());
        Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                ("text", Value::str("{}")),
            ])]),
        )])
    });
    let anyof_tool = mh_json::parse(
        r#"{"name":"get","description":"get","inputSchema":{"type":"object","properties":{"ids":{"anyOf":[{"type":"array","items":{"type":"string"}},{"type":"null"}]}}}}"#,
    )
    .unwrap();

    let backends: Vec<Arc<dyn Backend>> = vec![
        Arc::new(StubBackend {
            name: "chisel".into(),
            version: "0.28.0".into(),
            tools: vec![tool_def("diff_impact", true)],
            fail_start: None,
            reply_fn: Some(chisel_reply),
        }),
        Arc::new(StubBackend {
            name: "relatum".into(),
            version: "1.8.0".into(),
            tools: vec![anyof_tool],
            fail_start: None,
            reply_fn: Some(relatum_reply),
        }),
    ];

    let call_diff = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"chisel_diff_impact","arguments":{{"worktree_root":"{wt_s}","ref":"{base}"}}}}}}"#
    );
    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        call_diff.as_str(),
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"harness_status","arguments":{"verbose":true}}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"relatum_get","arguments":[1,2,3]}}}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"relatum_get","arguments":"{\"ids\":[\"x\"]}"}}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"harness_call","arguments":{"tool":"relatum_get","arguments":{"ids":"[\"a\",\"b\"]"}}}}"#,
    ];
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(main_repo.clone());
    opts.data_dir = Some(data_dir.clone());
    let replies = run_session(cfg, backends, &reqs, opts);

    // 1. Worktree verdict recorded RED using `arguments.worktree_root` + `arguments.ref`.
    let status_r = replies
        .iter()
        .find(|r| r.get("id").and_then(Value::as_i64) == Some(4))
        .unwrap();
    let status = mh_json::parse(&call_text(status_r)).unwrap();
    let red = status
        .get("gate")
        .and_then(|g| g.get("red"))
        .and_then(Value::as_array)
        .expect("gate.red");
    assert_eq!(red.len(), 1, "{status:?}");
    assert!(
        red[0].as_str().unwrap().contains("a.rs:1"),
        "expected wt-a red verdict: {red:?}"
    );

    // 2. Non-object `arguments` in harness_call rejected with JSON-RPC -32602.
    for id in [5, 6] {
        let r = replies
            .iter()
            .find(|r| r.get("id").and_then(Value::as_i64) == Some(id))
            .unwrap();
        assert_eq!(
            r.get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_i64),
            Some(-32602),
            "expected -32602 for id {id}: {r:?}"
        );
    }

    // 3. `anyOf: [array, null]` coerced JSON-array string to a real array (and bad calls never reached backend).
    let seen = relatum_seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let ids = seen[0]
        .get("ids")
        .and_then(Value::as_array)
        .expect("coerced array");
    assert_eq!(ids.len(), 2, "{seen:?}");

    let _ = std::fs::remove_dir_all(&root);
}
