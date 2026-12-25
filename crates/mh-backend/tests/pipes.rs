//! Regression tests for pipe and process edge cases (from an adversarial
//! review). On Unix the servers are tiny `/bin/sh` scripts; on Windows the
//! same steps are run by `mh-fake-mcp script` (see that binary), so each
//! test names both and the test body is shared.

use mh_backend::stdio::{Limits, StdioBackend};
use mh_backend::{Backend, CallError, CancelToken, EventSink};
use mh_core::BackendSpec;
use mh_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

static DIRS: AtomicUsize = AtomicUsize::new(0);

/// Reply to `initialize` with the id it carries (a restarted server gets a
/// new one) and read `notifications/initialized`.
#[cfg(unix)]
const HANDSHAKE: &str = r#"read l; id=$(printf '%s' "$l" | sed 's/.*"id":\([0-9]*\).*/\1/'); printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"; read l; "#;

#[cfg(windows)]
const FAKE: &str = env!("CARGO_BIN_EXE_mh-fake-mcp");

/// A server that does the handshake, then `unix` (a `/bin/sh` script) or
/// `windows` (`mh-fake-mcp script` steps).
fn sh(tag: &str, unix: &str, windows: &[&str], limits: Limits) -> StdioBackend {
    let n = DIRS.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mh-pipes-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    let spec = {
        let _ = windows;
        let script = format!("{HANDSHAKE}{unix}");
        BackendSpec::stdio("sh", "/bin/sh", &["-c", &script])
    };
    #[cfg(windows)]
    let spec = {
        let _ = unix;
        let mut args = vec!["script", "hs"];
        args.extend_from_slice(windows);
        BackendSpec::stdio("sh", FAKE, &args)
    };
    let sink: EventSink = Arc::new(|_, _| {});
    StdioBackend::new(&spec, vec![], &dir, sink).with_limits(limits)
}

/// Unix prints `exit status: N`, Windows `exit code: N`.
fn exited_with(e: &str, code: i32) -> bool {
    e.contains(&format!("exit status: {code}")) || e.contains(&format!("exit code: {code}"))
}

fn limits(call_ms: u64) -> Limits {
    Limits {
        handshake: Duration::from_secs(5),
        page: Duration::from_secs(5),
        call: Duration::from_millis(call_ms),
        restart_block: Duration::from_secs(30),
        shutdown_grace: Duration::from_millis(200),
    }
}

fn big_args(bytes: usize) -> Value {
    Value::obj(vec![("blob", Value::str("a".repeat(bytes)))])
}

/// A server that stops reading stdin: a call with more arguments than the
/// pipe holds must still honour its cancel token and limit.
#[test]
fn cancel_and_limit_fire_while_the_pipe_is_full() {
    let b = Arc::new(sh("wblock", "exec sleep 8", &["sleep:8000"], limits(300)));
    b.start().unwrap();
    let token = CancelToken::new();
    let (tx, rx) = mpsc::channel();
    let (b2, t2) = (b.clone(), token.clone());
    thread::spawn(move || {
        let t0 = Instant::now();
        let r = b2.call_tool("x", big_args(1 << 20), None, &t2);
        let _ = tx.send((r, t0.elapsed()));
    });
    thread::sleep(Duration::from_millis(200));
    token.cancel();
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok((r, took)) => assert!(
            matches!(r, Err(CallError::Cancelled) | Err(CallError::Timeout(_))),
            "{r:?} after {took:?}"
        ),
        Err(_) => panic!("call with a 300 ms limit, cancelled at 200 ms, still blocked after 3 s"),
    }
    // A second call (and its cancel notice) queue behind; the limit fires.
    let t0 = Instant::now();
    let r = b.call_tool("y", big_args(1 << 20), None, &CancelToken::new());
    assert!(matches!(r, Err(CallError::Timeout(_))), "{r:?}");
    assert!(t0.elapsed() < Duration::from_secs(2));
}

/// Same server: shutdown must not wait behind the stalled writer.
#[test]
fn shutdown_does_not_wait_on_a_stalled_writer() {
    let b = Arc::new(sh(
        "sdblock",
        "exec sleep 8",
        &["sleep:8000"],
        limits(60_000),
    ));
    b.start().unwrap();
    let b2 = b.clone();
    let call =
        thread::spawn(move || b2.call_tool("x", big_args(1 << 20), None, &CancelToken::new()));
    thread::sleep(Duration::from_millis(300));
    let (tx, rx) = mpsc::channel();
    let b3 = b.clone();
    thread::spawn(move || {
        let t0 = Instant::now();
        b3.shutdown();
        let _ = tx.send(t0.elapsed());
    });
    match rx.recv_timeout(Duration::from_secs(3)) {
        Ok(took) => assert!(took < Duration::from_secs(2), "shutdown took {took:?}"),
        Err(_) => panic!("shutdown (grace 200 ms) still blocked after 3 s"),
    }
    let r = call.join().unwrap();
    assert!(matches!(r, Err(CallError::Unavailable(_))), "{r:?}");
}

/// The server exits while a process it started keeps its stdout open:
/// the exit is noticed anyway.
#[test]
fn exit_is_noticed_while_a_grandchild_holds_stdout() {
    let b = sh(
        "grand",
        "read l; sleep 6 & exit 3",
        &["read", "spawn:6000:oe:bg:-", "exit:3"],
        limits(4_000),
    );
    b.start().unwrap();
    let t0 = Instant::now();
    let r = b.call_tool("x", Value::obj(vec![]), None, &CancelToken::new());
    let took = t0.elapsed();
    let st = b.status();
    match &r {
        Err(CallError::Unavailable(e)) => {
            assert!(exited_with(e, 3), "{e}");
            assert_eq!(st.error.as_deref(), Some(e.as_str()));
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
    assert!(took < Duration::from_secs(2), "took {took:?}");
    assert!(!st.up);
}

/// Between stdout EOF and the end of the connection, a new call must not
/// get the dead connection's raw write error: it restarts the server or
/// fails with the reason the status records.
#[test]
fn a_call_in_the_exit_window_matches_the_status() {
    // The grandchild keeps stderr (not stdout) open, so stdout ends at once
    // but the stderr wait runs its full time.
    let b = Arc::new(sh(
        "window",
        "read l; sleep 4 >/dev/null & exit 3",
        &["read", "spawn:4000:e:bg:-", "exit:3"],
        limits(10_000),
    ));
    b.start().unwrap();
    let b2 = b.clone();
    let first =
        thread::spawn(move || b2.call_tool("x", Value::obj(vec![]), None, &CancelToken::new()));
    thread::sleep(Duration::from_millis(300));
    let r = b.call_tool("y", Value::obj(vec![]), None, &CancelToken::new());
    let st = b.status();
    let _ = first.join();
    match &r {
        Err(CallError::Unavailable(e)) => {
            assert_eq!(
                st.error.as_deref(),
                Some(e.as_str()),
                "caller saw {e:?}, status (up = {}) says {:?}",
                st.up,
                st.error
            );
            // The restarted server finished its handshake, got the call and
            // exited on it: not a handshake timeout.
            assert!(!e.contains("initialize"), "{e}");
            assert!(exited_with(e, 3), "{e}");
        }
        other => panic!("expected the dead server to be restarted or reported, got {other:?}"),
    }
    assert_eq!(st.starts, 2, "the second call restarted the server");
}

/// A stdout line over the cap ends the connection with a clear reason
/// instead of being buffered whole.
#[test]
fn an_over_long_stdout_line_ends_the_connection() {
    let script = r#"read l; printf '{"jsonrpc":"2.0","id":2,"result":{"x":"'; head -c 67108864 /dev/zero | tr '\0' a; printf '"}}\n'; exec sleep 5"#;
    let b = sh(
        "bigline",
        script,
        &["read", "bigline:67108864", "sleep:5000"],
        limits(20_000),
    );
    let t0 = Instant::now();
    let r = b.call_tool("x", Value::obj(vec![]), None, &CancelToken::new());
    match &r {
        Err(CallError::Unavailable(e)) => {
            assert!(e.contains("longer than 32 MiB"), "{e}");
            assert_eq!(b.status().error.as_deref(), Some(e.as_str()));
        }
        other => panic!("expected Unavailable, got {}", clip(&format!("{other:?}"))),
    }
    assert!(t0.elapsed() < Duration::from_secs(10));
}

/// A long stderr line is kept cut, not whole.
#[test]
fn long_stderr_lines_are_cut() {
    let script = r#"head -c 1000000 /dev/zero | tr '\0' e >&2; echo >&2; exit 4"#;
    let b = sh(
        "bigerr",
        script,
        &["bigerr:1000000", "exit:4"],
        limits(5_000),
    );
    let e = match b.start() {
        // The handshake may finish before the exit.
        Ok(()) => match b.call_tool("x", Value::obj(vec![]), None, &CancelToken::new()) {
            Err(CallError::Unavailable(e)) => e,
            other => panic!("{other:?}"),
        },
        Err(CallError::Unavailable(e)) => e,
        Err(other) => panic!("{other:?}"),
    };
    assert!(e.contains("[line cut]"), "{}", clip(&e));
    assert!(e.len() < 8192, "reason is {} bytes", e.len());
}

/// A server that sends a ping while its stdin is full does not wedge the
/// reader: replies to other calls still arrive.
#[test]
fn ping_replies_do_not_block_the_reader() {
    // Never reads again; pings us 2000 times (each answer is queued), then
    // answers request 2.
    let script = r#"i=0; while [ $i -lt 2000 ]; do echo '{"jsonrpc":"2.0","id":"p'$i'","method":"ping"}'; i=$((i+1)); done; echo '{"jsonrpc":"2.0","id":2,"result":{"ok":true}}'; exec sleep 5"#;
    let b = sh(
        "ping",
        script,
        &[
            "pings:2000",
            r#"print:{"jsonrpc":"2.0","id":2,"result":{"ok":true}}"#,
            "sleep:5000",
        ],
        limits(5_000),
    );
    let r = b
        .call_tool("x", big_args(1 << 20), None, &CancelToken::new())
        .unwrap();
    assert_eq!(r.get("ok"), Some(&Value::Bool(true)));
}

fn clip(s: &str) -> String {
    s.chars().take(300).collect()
}

/// A malformed request from the server that happens to carry the id of our
/// pending call (servers number their requests on their own) is not our
/// reply: the call gets the real reply that follows.
#[test]
fn a_malformed_server_request_does_not_fail_our_call() {
    let script = r#"read l; id=$(printf '%s' "$l" | sed 's/.*"id":\([0-9]*\).*/\1/'); printf '{"jsonrpc":"2.0","id":%s,"method":"roots/list","params":{"x":"\\q"}}\n' "$id"; printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"; sleep 2"#;
    let b = sh(
        "badreq",
        script,
        &[
            "read",
            r#"print:{"jsonrpc":"2.0","id":$ID,"method":"roots/list","params":{"x":"\q"}}"#,
            r#"print:{"jsonrpc":"2.0","id":$ID,"result":{"ok":true}}"#,
            "sleep:2000",
        ],
        limits(5000),
    );
    let r = b.call_tool("x", Value::obj(vec![]), None, &CancelToken::new());
    assert!(r.is_ok(), "{r:?}");
}

/// A malformed reply to our call still fails it at once (0.4.1).
#[test]
fn a_malformed_reply_fails_the_call_at_once() {
    let script = r#"read l; id=$(printf '%s' "$l" | sed 's/.*"id":\([0-9]*\).*/\1/'); printf '{"jsonrpc":"2.0","id":%s,"result":{"x":"\\q"}}\n' "$id"; sleep 5"#;
    let b = sh(
        "badreply",
        script,
        &[
            "read",
            r#"print:{"jsonrpc":"2.0","id":$ID,"result":{"x":"\q"}}"#,
            "sleep:5000",
        ],
        limits(4000),
    );
    let t = Instant::now();
    let r = b.call_tool("x", Value::obj(vec![]), None, &CancelToken::new());
    assert!(
        matches!(r, Err(CallError::Rpc { code: -32700, .. })),
        "{r:?}"
    );
    assert!(t.elapsed() < Duration::from_secs(2));
}

/// A server that reads one request at a time, busy with a slow call while
/// one large call (over `MAX_BACKLOG`) is being written to it, is not
/// stopped by the next small message: the line being written is not a
/// backlog.
#[test]
fn one_large_call_to_a_busy_server_is_not_a_backlog() {
    let perl = r#"$|=1; while (my $l = <STDIN>) { my ($id) = $l =~ /"id":(\d+)/; next unless defined $id; if ($l =~ /"name":"a"/) { sleep 2 } print "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}\n"; }"#;
    let n = DIRS.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("mh-pipes-big-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(unix)]
    let spec = BackendSpec::stdio("pl", "perl", &["-e", perl]);
    #[cfg(windows)]
    let spec = {
        let _ = perl;
        BackendSpec::stdio("pl", FAKE, &["script", "serial"])
    };
    let sink: EventSink = Arc::new(|_, _| {});
    let b = Arc::new(
        StdioBackend::new(&spec, vec![], &dir, sink)
            .with_limits(limits(20_000))
            .with_max_outbound_line(usize::MAX),
    );
    b.start().unwrap();
    let b1 = b.clone();
    let slow =
        thread::spawn(move || b1.call_tool("a", Value::obj(vec![]), None, &CancelToken::new()));
    thread::sleep(Duration::from_millis(200));
    let b2 = b.clone();
    let big = thread::spawn(move || {
        b2.call_tool(
            "b",
            big_args(mh_backend::stdio::MAX_BACKLOG + (1 << 20)),
            None,
            &CancelToken::new(),
        )
    });
    thread::sleep(Duration::from_millis(500));
    let small = b.call_tool("c", Value::obj(vec![]), None, &CancelToken::new());
    assert!(small.is_ok(), "small: {small:?}");
    assert!(slow.join().unwrap().is_ok());
    assert!(big.join().unwrap().is_ok());
}
