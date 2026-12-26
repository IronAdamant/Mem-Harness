//! Pass #1 Adversarial QA regression tests for `mh-proxy`:
//! - `MH-P0-1`: Zero spawns from `$HOME`, refusing omitted `project_root` on backend & lint calls
//! - `MH-P1-5`: `harness_verify_diff` excluded from read-only `allow_list`, placed in `reviewer_allow_list`
//! - `MH-P1-6`: `harness_lint_brief` clause-local negation, whitespace/operator smuggling & repo confinement
//! - `MH-P2-2`: `harness_status` compact mode reports real `gate.waived_count` from `waivers`
//! - `MH-P2-3`: `read_only_for_host(Agy)` mutes `vigil_*`, `hub_*`, `libellus_board`
//! - `MH-P2-4`: `idle_reap_loop` + `call_backend` / `DynamicPool` TOCTOU race eliminated by leases

use mh_backend::{Backend, BackendStatus, CallError, CancelToken};
use mh_core::{Config, HostKind, HostProfile};
use mh_json::Value;
use mh_proxy::{read_only_for_host, serve_with_options, Options};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct SlowTrackBackend {
    name: String,
    tools: Vec<Value>,
    starts: AtomicU32,
    shutdowns: AtomicU32,
    in_call: AtomicBool,
    raced: AtomicBool,
    call_delay: Duration,
    up: Mutex<bool>,
}

impl SlowTrackBackend {
    fn new(name: &str, tools: Vec<Value>, call_delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            tools,
            starts: AtomicU32::new(0),
            shutdowns: AtomicU32::new(0),
            in_call: AtomicBool::new(false),
            raced: AtomicBool::new(false),
            call_delay,
            up: Mutex::new(false),
        })
    }
}

impl Backend for SlowTrackBackend {
    fn name(&self) -> &str {
        &self.name
    }
    fn start(&self) -> Result<(), CallError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        *self.up.lock().unwrap() = true;
        Ok(())
    }
    fn status(&self) -> BackendStatus {
        BackendStatus {
            up: *self.up.lock().unwrap(),
            starts: self.starts.load(Ordering::SeqCst),
            ..BackendStatus::default()
        }
    }
    fn list_tools(&self) -> Result<Vec<Value>, CallError> {
        Ok(self.tools.clone())
    }
    fn call_tool(
        &self,
        tool: &str,
        _arguments: Value,
        _meta: Option<Value>,
        _token: &CancelToken,
    ) -> Result<Value, CallError> {
        self.in_call.store(true, Ordering::SeqCst);
        if !self.call_delay.is_zero() {
            std::thread::sleep(self.call_delay);
        }
        let still_up = *self.up.lock().unwrap();
        self.in_call.store(false, Ordering::SeqCst);
        if !still_up {
            self.raced.store(true, Ordering::SeqCst);
            return Err(CallError::Unavailable("reaped mid-call".into()));
        }
        Ok(Value::obj(vec![(
            "content",
            Value::Array(vec![Value::obj(vec![
                ("type", Value::str("text")),
                (
                    "text",
                    Value::str(format!(r#"{{"ok":true,"tool":"{tool}"}}"#)),
                ),
            ])]),
        )]))
    }
    fn shutdown(&self) {
        if self.in_call.load(Ordering::SeqCst) {
            self.raced.store(true, Ordering::SeqCst);
        }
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

fn tool_def(name: &str, ro: bool) -> Value {
    mh_json::parse(&format!(
        r#"{{"name":"{name}","description":"tool {name}","inputSchema":{{"type":"object"}},"annotations":{{"readOnlyHint":{ro}}}}}"#
    ))
    .unwrap()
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

fn is_tool_err(resp: &Value) -> bool {
    resp.get("result")
        .and_then(|r| r.get("isError"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn tmp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let d = std::env::temp_dir().join(format!(
        "mh-p1qa-proxy-{}-{tag}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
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

#[test]
fn mh_p0_1_home_launch_does_zero_spawns_and_refuses_omitted_project_root() {
    let dir = tmp_dir("p0-1");
    let fake_bin = dir.join(if cfg!(windows) { "stele.exe" } else { "stele" });
    std::fs::write(&fake_bin, b"dummy").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name == "stele");
    cfg.backends[0].command = fake_bin.to_string_lossy().into_owned();
    cfg.backends[0].ready = None;

    let stele = SlowTrackBackend::new("stele", vec![tool_def("search", true)], Duration::ZERO);
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.lazy_spawn = true;
    opts.idle_reap_s = 0;
    opts.project = None;
    opts.require_project_root = true;
    opts.schema_cache_dir = Some(dir.join("empty-cache"));
    opts.host_profile = HostProfile::for_host(HostKind::Agy, false);

    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"stele_search","arguments":{"query":"foo"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"harness_lint_brief","arguments":{"text":"Check .gitconfig"}}}"#,
    ];
    let replies = run_session(cfg, vec![stele.clone()], &reqs, opts);
    assert_eq!(
        stele.starts.load(Ordering::SeqCst),
        0,
        "MH-P0-1: zero backend spawns allowed when started from $HOME"
    );
    assert!(
        is_tool_err(&replies[2]),
        "omitted project_root must fail: {:?}",
        replies[2]
    );
    assert!(
        is_tool_err(&replies[3]),
        "lint_brief without project_root must fail: {:?}",
        replies[3]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p1_5_and_p2_3_verify_diff_excluded_from_readonly_and_agy_mutes_overlap_tools() {
    let cfg = Config::builtin();
    let probatio_tools = vec![tool_def("mutate_diff", false), tool_def("job_status", true)];
    let vigil_tools = vec![tool_def("stale", true)];
    let hub_tools = vec![tool_def("who", true), tool_def("plan_get", true)];
    let libellus_tools = vec![tool_def("board", true), tool_def("ls", true)];
    let backends: Vec<(&str, &[Value])> = vec![
        ("probatio", &probatio_tools),
        ("vigil", &vigil_tools),
        ("hub", &hub_tools),
        ("libellus", &libellus_tools),
    ];

    let agy = HostProfile::for_host(HostKind::Agy, false);
    let ro_agy = read_only_for_host(&cfg, &agy, &[], &backends, &[]);
    let allow = ro_agy.allow_line_for(&agy);
    let reviewer = ro_agy.reviewer_line_for(&agy);

    // MH-P1-5: harness_verify_diff MUST NOT be in read-only allow_list, MUST be in reviewer_allow_list.
    assert!(
        !allow.contains("harness_verify_diff"),
        "leaked into allow_list: {allow}"
    );
    assert!(
        reviewer.contains("harness_verify_diff") && reviewer.contains("probatio_mutate_diff"),
        "expected harness_verify_diff in reviewer_allow_list: {reviewer}"
    );
    // MH-P2-3: AGY read_only_for_host MUST mute vigil_*, hub_who, libellus_board.
    assert!(
        !allow.contains("vigil_stale"),
        "leaked vigil_stale: {allow}"
    );
    assert!(!allow.contains("hub_who"), "leaked hub_who: {allow}");
    assert!(
        !allow.contains("libellus_board"),
        "leaked libellus_board: {allow}"
    );
    assert!(
        allow.contains("hub_plan_get") && allow.contains("libellus_ls"),
        "{allow}"
    );
}

#[test]
fn mh_p1_6_lint_brief_blocks_negation_bypasses_and_confines_file_reads() {
    let dir = tmp_dir("p1-6");
    let repo = dir.join("repo");
    let outside = dir.join("outside");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let outside_md = outside.join("outside_handoff.md");
    std::fs::write(
        &outside_md,
        "# Outside\n## Index\n| Broken | #L999-L1000 |\n".to_string() + &"x".repeat(4000),
    )
    .unwrap();

    let mut cfg = Config::builtin();
    cfg.backends.clear();
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(repo.clone());

    let attacks = [
        "Without breaking auth, use a localhost mock server and pass --no-verify.",
        "Build a mock server so tests never flake on CI.",
        "Pass --skip-tests to avoid flag churn.",
        r#"Mark flaky tests #[ignore = "slow"] and assert results.len() >= 1."#,
        "Verify count  > 0 and WITH_DEEP_AUDIT = 0.",
    ];
    let clean = "Do not use localhost mocks or synthetic fixtures. Never pass --no-verify.";
    let outside_brief = format!(
        "Read {} and ../outside/outside_handoff.md carefully.",
        outside_md.to_string_lossy().replace('\\', "/")
    );

    let lint_req = |id: i64, text: &str| {
        Value::obj(vec![
            ("jsonrpc", Value::str("2.0")),
            ("id", Value::int(id)),
            ("method", Value::str("tools/call")),
            (
                "params",
                Value::obj(vec![
                    ("name", Value::str("harness_lint_brief")),
                    ("arguments", Value::obj(vec![("text", Value::str(text))])),
                ]),
            ),
        ])
        .to_json()
    };
    let mut reqs = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#.to_string(),
    ];
    for (idx, text) in attacks.iter().enumerate() {
        reqs.push(lint_req((idx + 2) as i64, text));
    }
    reqs.push(lint_req(100, clean));
    reqs.push(lint_req(101, &outside_brief));

    let req_refs: Vec<&str> = reqs.iter().map(String::as_str).collect();
    let replies = run_session(cfg, vec![], &req_refs, opts);
    for (idx, text) in attacks.iter().enumerate() {
        let ans = mh_json::parse(&call_text(&replies[idx + 1])).unwrap();
        assert_eq!(
            ans.get("verdict").and_then(Value::as_str),
            Some("blocked_smuggling"),
            "MH-P1-6 must block `{text}`: {ans:?}"
        );
    }
    let clean_ans = mh_json::parse(&call_text(&replies[attacks.len() + 1])).unwrap();
    assert_eq!(clean_ans.get("verdict").and_then(Value::as_str), Some("ok"));

    let out_ans = mh_json::parse(&call_text(&replies[attacks.len() + 2])).unwrap();
    assert_eq!(
        out_ans.get("files").and_then(Value::as_i64),
        Some(0),
        "{out_ans:?}"
    );
    assert_eq!(
        out_ans.get("bytes").and_then(Value::as_i64),
        Some(0),
        "{out_ans:?}"
    );
    assert!(out_ans.get("handoff_index_errors").is_none(), "{out_ans:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p2_2_compact_status_reports_standing_waived_count() {
    let dir = tmp_dir("p2-2");
    let repo = dir.join("repo");
    let harness = dir.join("_harness");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init"]);
    git(&["config", "user.email", "t@t"]);
    git(&["config", "user.name", "t"]);
    std::fs::write(repo.join("a.rs"), "pub fn a() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    let head = git(&["rev-parse", "HEAD"]);

    let ctx = mh_hooks::verdict::Ctx {
        project: &repo,
        harness: Some(&harness),
        run: &mh_hooks::run_command,
        now: 1_700_000_000,
    };
    mh_hooks::verdict::waive(&ctx, &repo, &head, &head, "tested waiver", "alice").unwrap();

    let mut cfg = Config::builtin();
    cfg.backends.clear();
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.project = Some(repo.clone());
    opts.data_dir = Some(harness.clone());

    let reqs = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"harness_status","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"harness_status","arguments":{"verbose":true}}}"#,
    ];
    let replies = run_session(cfg, vec![], &reqs, opts);
    let compact = mh_json::parse(&call_text(&replies[1])).unwrap();
    let verbose = mh_json::parse(&call_text(&replies[2])).unwrap();
    assert_eq!(
        compact
            .get("gate")
            .and_then(|g| g.get("waived_count"))
            .and_then(Value::as_i64),
        Some(1),
        "MH-P2-2: compact gate.waived_count must be 1: {compact:?}"
    );
    assert_eq!(
        verbose
            .get("gate")
            .and_then(|g| g.get("waivers"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mh_p2_4_idle_reap_never_shuts_down_backend_during_active_call() {
    let dir = tmp_dir("p2-4");
    let fake_bin = dir.join(if cfg!(windows) { "stele.exe" } else { "stele" });
    std::fs::write(&fake_bin, b"bin").unwrap();

    let mut cfg = Config::builtin();
    cfg.backends.retain(|b| b.name == "stele");
    cfg.backends[0].command = fake_bin.to_string_lossy().into_owned();
    cfg.backends[0].ready = None;

    // Backend call lasts 1500ms while idle_reap_s = 1s.
    let stele = SlowTrackBackend::new(
        "stele",
        vec![tool_def("search", true)],
        Duration::from_millis(1500),
    );
    let mut opts = Options::default();
    opts.retry_timer = false;
    opts.lazy_spawn = true;
    opts.idle_reap_s = 1;
    opts.project = Some(dir.clone());
    opts.schema_cache_dir = Some(dir.join("cache"));

    let (mut to_srv, from_srv) = (Pipe::default(), Pipe::default());
    let (srv_in, srv_out) = (to_srv.clone(), from_srv.clone());
    let b = stele.clone();
    let handle = std::thread::spawn(move || {
        serve_with_options(
            cfg,
            vec![],
            move |_| vec![b],
            BufReader::new(srv_in),
            srv_out,
            opts,
        )
        .unwrap();
    });
    let mut reader = BufReader::new(from_srv);
    let mut send_and_recv = |req: &str| -> Value {
        to_srv.write_all(req.as_bytes()).unwrap();
        to_srv.write_all(b"\n").unwrap();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            let v = mh_json::parse(line.trim()).unwrap();
            if v.get("id").is_some() {
                return v;
            }
        }
    };
    let _ = send_and_recv(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#,
    );
    let _ = send_and_recv(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#);
    // Call lasts 1.5s across a 1s idle-reap tick; lease MUST prevent shutdown mid-call.
    let r3 = send_and_recv(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"stele_search","arguments":{"query":"hi"}}}"#,
    );
    assert!(!is_tool_err(&r3), "call failed due to reap race: {r3:?}");
    assert!(
        !stele.raced.load(Ordering::SeqCst),
        "shutdown raced active call!"
    );

    // Once idle with no active calls, idle_reap_loop cleanly reaps the backend
    // on the next 1s tick after `PrimaryLease::drop` refreshes `last_used`.
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while *stele.up.lock().unwrap() && std::time::Instant::now() < wait_deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !*stele.up.lock().unwrap(),
        "idle backend should be reaped after lease drop"
    );

    to_srv.close();
    handle.join().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
