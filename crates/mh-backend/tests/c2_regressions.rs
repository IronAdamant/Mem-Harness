//! Combined Suite #2 regression tests for `mh-backend`:
//! - `C2-CB-1`: Outbound JSON-RPC line cap (`<= 4 MiB` default, `<= 1 MiB` for `hub`)
//!   returning immediate `-32600` before writing, AND failing pending waiter(s) cleanly
//!   when a backend returns a JSON-RPC error with `id: null`.

use mh_backend::stdio::{Limits, StdioBackend};
use mh_backend::{Backend, CallError, CancelToken, EventSink};
use mh_core::BackendSpec;
use mh_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FAKE_MCP: &str = env!("CARGO_BIN_EXE_mh-fake-mcp");

fn tmp_dir(tag: &str) -> PathBuf {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("mh-c2-backend-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn c2_cb1_caps_outbound_lines_4mib_default_and_1mib_hub_without_hanging() {
    let dir = tmp_dir("cap");
    let sink: EventSink = Arc::new(|_, _| {});

    // Hub caps outbound JSON-RPC line at <= 1 MiB.
    let hub_spec = BackendSpec::stdio("hub", FAKE_MCP, &["script", "hs", "sleep:5000"]);
    let hub = StdioBackend::new(&hub_spec, vec![], &dir, sink.clone());
    hub.start().unwrap();
    let t0 = Instant::now();
    let err = hub
        .call_tool(
            "seal_put",
            Value::obj(vec![("data", Value::str("X".repeat(1 << 20)))]),
            None,
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err, CallError::Rpc { code: -32600, .. }),
        "hub >1 MiB must fail immediately with -32600: {err:?}"
    );
    assert!(t0.elapsed() < Duration::from_secs(2));
    hub.shutdown();

    // Default backend caps outbound JSON-RPC line at <= 4 MiB.
    let mnema_spec = BackendSpec::stdio("mnema", FAKE_MCP, &["script", "hs", "sleep:5000"]);
    let mnema = StdioBackend::new(&mnema_spec, vec![], &dir, sink);
    mnema.start().unwrap();
    let t1 = Instant::now();
    let err4 = mnema
        .call_tool(
            "recall",
            Value::obj(vec![("query", Value::str("A".repeat(4 << 20)))]),
            None,
            &CancelToken::new(),
        )
        .unwrap_err();
    assert!(
        matches!(err4, CallError::Rpc { code: -32600, .. }),
        "default >4 MiB must fail immediately with -32600: {err4:?}"
    );
    assert!(t1.elapsed() < Duration::from_secs(2));
    mnema.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c2_cb1_backend_null_id_error_fails_pending_waiter_immediately() {
    let dir = tmp_dir("nullid");
    let sink: EventSink = Arc::new(|_, _| {});
    let spec = BackendSpec::stdio(
        "nullerr",
        FAKE_MCP,
        &[
            "script",
            "hs",
            "read",
            r#"print:{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"request exceeds maximum line size"}}"#,
            "sleep:5000",
        ],
    );
    let b = StdioBackend::new(&spec, vec![], &dir, sink).with_limits(Limits {
        handshake: Duration::from_secs(5),
        page: Duration::from_secs(5),
        call: Duration::from_secs(5),
        restart_block: Duration::from_secs(1),
        shutdown_grace: Duration::from_secs(1),
    });
    let t0 = Instant::now();
    let res = b.call_tool("x", Value::obj(vec![]), None, &CancelToken::new());
    assert!(
        matches!(
            res,
            Err(CallError::Rpc {
                code: -32600,
                ref message,
                ..
            }) if message.contains("maximum line size")
        ),
        "id:null error must resolve pending waiter cleanly: {res:?}"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "must not wait out call timeout ({:?})",
        t0.elapsed()
    );
    b.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}
