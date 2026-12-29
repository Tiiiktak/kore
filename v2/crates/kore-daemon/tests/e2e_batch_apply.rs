//! End-to-end tests for `batch.apply`:
//! 1. A successful multi-op batch applies each real mutating control method in order.
//! 2. `on_error: "abort"` (default) stops at the first failing op, prefixes the
//!    error with `<op index> (<method>): `, and keeps earlier ops applied.
//! 3. `on_error: "continue"` runs every op and reports per-op results.
//! 4. Disallowed ops (async/PTY-spawning, R3, recursion, terminal creators) are
//!    rejected with `bad_request` before any op runs.
//! 5. `idempotency_key` replays the cached successful batch result.
//! 6. A WS batch that fails midway still delivers exactly one response frame.

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::identity::mint_uuid_v7;
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::object_model::{
    BlockEntity, BlockId, BlockListing, LayerEntity, LayerKind, SessionEntity, SessionId,
    SessionView, StoreChange, TreeNode, WindowEntity, WindowId, FULL_RECT, TERMINAL_CREATOR,
    TERMINAL_SHELL_FLAVOR,
};
use kore_pty::PtyManager;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kore-batch-apply-{tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
    dir
}

async fn spawn_daemon(token: &str, rdir: PathBuf) -> (SocketAddr, DaemonState) {
    let pty = PtyManager::boot("batch-host".into(), rdir.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = DaemonState::new(
        "batch-host".into(),
        "batch-host".into(),
        "batch-host".into(),
        "127.0.0.1".into(),
        addr.port(),
        token.into(),
        None,
        None,
        Arc::clone(&pty),
        &rdir,
    );
    let app = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, state)
}

struct Seeded {
    session_id: SessionId,
    window_id: WindowId,
    block_id: BlockId,
}

fn seed_session(st: &DaemonState, label: &str) -> Seeded {
    let sid = SessionId::from_uuid(mint_uuid_v7());
    let wid = WindowId::from_uuid(mint_uuid_v7());
    let bid = BlockId::from_uuid(mint_uuid_v7());
    let lid = kore_proto::object_model::LayerId::from_uuid(mint_uuid_v7());
    let host_id = st.identity.host_id.clone();
    let node_id = st.identity.node_id.clone();
    st.model_store
        .mutate_sync(StoreChange::Unrevisioned, |store| {
            store.sessions.push(SessionEntity {
                session_id: sid.clone(),
                label: label.into(),
                auto_label: label.into(),
                revision: 1,
                active_window_id: Some(wid.clone()),
                windows: vec![WindowEntity {
                    window_id: wid.clone(),
                    label: "Main".into(),
                    layers: vec![LayerEntity {
                        layer_id: lid,
                        kind: LayerKind::Tiled,
                        bounds: FULL_RECT,
                        state: None,
                        root: Some(TreeNode::Block {
                            block_id: bid.clone(),
                        }),
                        last_focused_block_id: Some(bid.clone()),
                    }],
                    tiled_zoomed_block_id: None,
                    zoomed_block_id: None,
                    focused_block_id: Some(bid.clone()),
                    layer_focus_order: Vec::new(),
                }],
                detached_block_ids: Vec::new(),
            });
            store.blocks.push(BlockEntity {
                block_id: bid.clone(),
                session_id: sid.clone(),
                label: "shell".into(),
                creator_name: TERMINAL_CREATOR.into(),
                flavor: TERMINAL_SHELL_FLAVOR.into(),
                host_id,
                node_id: Some(node_id),
                legacy_node_ip: None,
                options: None,
                panel_config: None,
                created_at_ms: 1,
                last_exit: None,
            });
            Ok(())
        })
        .unwrap();
    Seeded {
        session_id: sid,
        window_id: wid,
        block_id: bid,
    }
}

async fn rest_call(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    method: &str,
    body: Value,
) -> (u16, Value) {
    let resp = http
        .post(format!("{base}/api/v2/call/{method}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let value: Value = resp.json().await.unwrap();
    (status, value)
}

async fn session_view(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    session_id: &SessionId,
) -> SessionView {
    let (status, body) = rest_call(
        http,
        base,
        token,
        "session.view",
        json!({ "session_id": session_id.0 }),
    )
    .await;
    assert_eq!(status, 200, "session.view failed: {body}");
    serde_json::from_value(body).unwrap()
}

async fn block_labels(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    session_id: &SessionId,
) -> Vec<BlockListing> {
    let (status, body) = rest_call(
        http,
        base,
        token,
        "session.list_blocks",
        json!({ "session_id": session_id.0 }),
    )
    .await;
    assert_eq!(status, 200, "session.list_blocks failed: {body}");
    serde_json::from_value(body["blocks"].clone()).unwrap()
}

#[tokio::test]
async fn e2e_batch_apply_success_applies_multi_op_batch() {
    let rdir = temp_dir("ok");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-batch-ok";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let seeded = seed_session(&st, "original");

    let (status, body) = rest_call(
        &http,
        &base,
        token,
        "batch.apply",
        json!({
            "ops": [
                { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "renamed" } },
                { "method": "session.set_window_label", "args": { "session_id": seeded.session_id.0, "window_id": seeded.window_id.0, "label": "win-renamed" } },
                { "method": "session.set_block_label", "args": { "session_id": seeded.session_id.0, "block_id": seeded.block_id.0, "label": "blk-renamed" } }
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "batch.apply failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["applied"], 3);
    assert!(body.get("failed").is_none());
    let results = body["results"].as_array().expect("results array");
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["method"], "session.set_label");
    assert_eq!(results[1]["method"], "session.set_window_label");
    assert_eq!(results[2]["method"], "session.set_block_label");
    for r in results {
        assert_eq!(r["ok"], true);
        assert!(r["result"]["revision"].as_u64().is_some());
    }

    let view = session_view(&http, &base, token, &seeded.session_id).await;
    assert_eq!(view.label, "renamed");
    assert_eq!(view.windows[0].label, "win-renamed");
    let blocks = block_labels(&http, &base, token, &seeded.session_id).await;
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].label, "blk-renamed");
}

#[tokio::test]
async fn e2e_batch_apply_abort_stops_at_first_failure() {
    let rdir = temp_dir("abort");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-batch-abort";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let seeded = seed_session(&st, "original");
    let missing = SessionId::from_uuid(mint_uuid_v7());

    let (status, body) = rest_call(
        &http,
        &base,
        token,
        "batch.apply",
        json!({
            "ops": [
                { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "applied-before-abort" } },
                { "method": "session.set_label", "args": { "session_id": missing.0, "label": "boom" } },
                { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "never-applied" } }
            ]
        }),
    )
    .await;
    assert_eq!(status, 404, "abort error keeps original status: {body}");
    assert_eq!(body["error"]["code"], "session_not_found");
    assert_eq!(body["error"]["status"], 404);
    let message = body["error"]["message"].as_str().expect("error message");
    assert!(
        message.starts_with("batch op 1 (session.set_label): "),
        "message must be prefixed with index and method, got {message:?}"
    );

    // Not transactional: the earlier op stays applied, the later one never ran.
    let view = session_view(&http, &base, token, &seeded.session_id).await;
    assert_eq!(view.label, "applied-before-abort");
}

#[tokio::test]
async fn e2e_batch_apply_continue_reports_each_op() {
    let rdir = temp_dir("continue");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-batch-cont";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let seeded = seed_session(&st, "original");
    let missing = SessionId::from_uuid(mint_uuid_v7());

    let (status, body) = rest_call(
        &http,
        &base,
        token,
        "batch.apply",
        json!({
            "on_error": "continue",
            "ops": [
                { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "cont-applied" } },
                { "method": "session.set_label", "args": { "session_id": missing.0, "label": "boom" } },
                { "method": "session.set_window_label", "args": { "session_id": seeded.session_id.0, "window_id": seeded.window_id.0, "label": "cont-window" } }
            ]
        }),
    )
    .await;
    assert_eq!(status, 200, "on_error=continue returns Ok: {body}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["applied"], 2);
    assert_eq!(body["failed"], 1);
    let results = body["results"].as_array().expect("results array");
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["ok"], false);
    assert_eq!(results[1]["method"], "session.set_label");
    assert_eq!(results[1]["error"]["code"], "session_not_found");
    assert_eq!(results[1]["error"]["status"], 404);
    assert!(results[1]["error"]["message"].as_str().is_some_and(|m| !m.is_empty()));
    assert_eq!(results[2]["ok"], true);

    let view = session_view(&http, &base, token, &seeded.session_id).await;
    assert_eq!(view.label, "cont-applied");
    assert_eq!(view.windows[0].label, "cont-window");
}

#[tokio::test]
async fn e2e_batch_apply_validates_operations_before_running() {
    let rdir = temp_dir("validate");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-batch-validate";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let seeded = seed_session(&st, "original");

    // Each rejected batch starts with a valid set_label; preflight validation
    // must reject the whole batch before that op runs.
    let bad_batches = vec![
        json!({ "ops": [] }),
        json!({ "ops": vec![json!({ "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "x" } }); 65] }),
        json!({ "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "should-not-apply" } },
            { "method": "session.new_window", "args": {} }
        ] }),
        json!({ "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "should-not-apply" } },
            { "method": "batch.apply", "args": { "ops": [{ "method": "session.list", "args": {} }] } }
        ] }),
        json!({ "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "should-not-apply" } },
            { "method": "kore.terminal.write", "args": {} }
        ] }),
        json!({ "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "should-not-apply" } },
            { "method": "terminal.write", "args": {} }
        ] }),
        json!({ "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "should-not-apply" } },
            { "method": "session.destroy", "args": { "session_id": seeded.session_id.0 } }
        ] }),
        json!({ "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "should-not-apply" } },
            { "method": "block.method", "args": {} }
        ] }),
        // A WsOnly method is rejected on a REST call.
        json!({ "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "should-not-apply" } },
            { "method": "client.set_label", "args": { "label": "nope" } }
        ] }),
        // Unknown field on the batch request.
        json!({ "ops": [{ "method": "session.list", "args": {} }], "unknown": true }),
        // Unknown field on an op.
        json!({ "ops": [{ "method": "session.list", "args": {}, "bogus": 1 }] }),
        // Invalid idempotency key.
        json!({ "ops": [{ "method": "session.list", "args": {} }], "idempotency_key": "" }),
        // Invalid on_error value.
        json!({ "ops": [{ "method": "session.list", "args": {} }], "on_error": "skip" }),
        // args must be an object or null.
        json!({ "ops": [{ "method": "session.list", "args": "nope" }] }),
    ];

    for (i, batch) in bad_batches.into_iter().enumerate() {
        let (status, body) = rest_call(&http, &base, token, "batch.apply", batch).await;
        assert_eq!(status, 400, "batch {i} must be bad_request, got {status}: {body}");
        assert_eq!(body["error"]["code"], "bad_request", "batch {i}: {body}");
    }

    let view = session_view(&http, &base, token, &seeded.session_id).await;
    assert_eq!(view.label, "original", "rejected batches must not apply earlier ops");
}

#[tokio::test]
async fn e2e_batch_apply_idempotency_key_replays_cached_result() {
    let rdir = temp_dir("idem");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-batch-idem";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let seeded = seed_session(&st, "original");

    let first_batch = json!({
        "idempotency_key": "batch-idem-1",
        "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "first-label" } }
        ]
    });
    let (status, first) = rest_call(&http, &base, token, "batch.apply", first_batch).await;
    assert_eq!(status, 200, "first batch failed: {first}");
    assert_eq!(first["ok"], true);
    let revision = session_view(&http, &base, token, &seeded.session_id).await.revision;

    // Same key, different payload: must replay the cached result without executing.
    let second_batch = json!({
        "idempotency_key": "batch-idem-1",
        "ops": [
            { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "second-label" } }
        ]
    });
    let (status, second) = rest_call(&http, &base, token, "batch.apply", second_batch).await;
    assert_eq!(status, 200, "replay failed: {second}");
    assert_eq!(second, first, "replay must return the cached result verbatim");

    let view = session_view(&http, &base, token, &seeded.session_id).await;
    assert_eq!(view.label, "first-label");
    assert_eq!(view.revision, revision, "replay must not mutate the store");
}

async fn next_ws_frame<S>(stream: &mut S) -> Value
where
    S: futures_util::Stream<Item = Result<WsMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => return serde_json::from_str(&t).unwrap(),
            Ok(Some(Ok(WsMsg::Ping(_))))
            | Ok(Some(Ok(WsMsg::Pong(_))))
            | Ok(Some(Ok(WsMsg::Binary(_)))) => continue,
            other => panic!("expected Text WS frame, got {other:?}"),
        }
    }
    panic!("timed out waiting for WS text frame");
}

#[tokio::test]
async fn e2e_batch_apply_ws_sends_exactly_one_response_on_failure() {
    let rdir = temp_dir("ws");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-batch-ws";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let seeded = seed_session(&st, "original");
    let missing = SessionId::from_uuid(mint_uuid_v7());

    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://{addr}/ws?token={token}"))
        .await
        .unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({
            "t": "hello",
            "api_revision": 1,
            "client": { "kind": "app", "platform": "linux", "instance_id": "batch-e2e" }
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let welcome = next_ws_frame(&mut stream).await;
    assert_eq!(welcome["t"], "welcome");

    // Join all sessions so inner ops with `attach: any` pass their attach check.
    sink.send(WsMsg::Text(
        json!({ "t": "request", "id": "attach-1", "method": "session.attach_all", "payload": { "event_scope": "all" } })
            .to_string(),
    ))
    .await
    .unwrap();
    loop {
        let frame = next_ws_frame(&mut stream).await;
        if frame["t"] == "response" && frame["id"] == "attach-1" {
            assert!(frame.get("error").is_none(), "attach_all failed: {frame}");
            break;
        }
    }

    let request_id = "batch-ws-fail-1";
    sink.send(WsMsg::Text(
        json!({
            "t": "request",
            "id": request_id,
            "method": "batch.apply",
            "payload": {
                "ops": [
                    { "method": "session.set_label", "args": { "session_id": seeded.session_id.0, "label": "ws-applied" } },
                    { "method": "session.set_label", "args": { "session_id": missing.0, "label": "ws-boom" } }
                ]
            }
        })
        .to_string(),
    ))
    .await
    .unwrap();

    let mut responses = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while responses.is_empty() && Instant::now() < deadline {
        let frame = next_ws_frame(&mut stream).await;
        if frame["t"] == "response" {
            responses.push(frame);
        }
    }
    assert_eq!(responses.len(), 1, "expected one response frame, got {responses:?}");
    assert_eq!(responses[0]["id"], request_id);
    assert!(
        responses[0]["error"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("batch op 1 (session.set_label): ")),
        "unexpected error frame: {}",
        responses[0]
    );

    // Keep listening for a window after the response; no extra response for this
    // request may arrive, even though `session.set_label` handlers call
    // `origin.send_ws_response` internally.
    let quiet_until = Instant::now() + Duration::from_millis(400);
    while Instant::now() < quiet_until {
        match tokio::time::timeout(Duration::from_millis(80), stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                let frame: Value = serde_json::from_str(&t).unwrap();
                if frame["t"] == "response" {
                    responses.push(frame);
                }
            }
            Ok(Some(Ok(WsMsg::Ping(_))))
            | Ok(Some(Ok(WsMsg::Pong(_))))
            | Ok(Some(Ok(WsMsg::Binary(_))))
            | Ok(Some(Ok(WsMsg::Frame(_)))) => continue,
            Ok(Some(Ok(WsMsg::Close(_)))) => break,
            Ok(Some(Err(e))) => panic!("ws error: {e}"),
            Ok(None) => break,
            Err(_) => {}
        }
    }
    assert_eq!(
        responses.len(),
        1,
        "batch.apply must deliver exactly one response frame, got {responses:?}"
    );

    // Earlier op stayed applied.
    let view = session_view(&http, &base, token, &seeded.session_id).await;
    assert_eq!(view.label, "ws-applied");
}
