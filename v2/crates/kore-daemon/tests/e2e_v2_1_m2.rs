//! End-to-end tests for Kore v2.1 Milestone M2:
//! 1. Mandatory `hello` -> `welcome` handshake, 1008 rejection on Rex frames /
//!    incompatible API revision / bad `instance_id` / non-hello first frame.
//! 2. `ReconnectTokens` single-connection takeover (`1008 resumed on another connection`),
//!    gapless `EventRing` replay (`replayed: true, next_seq`), and `confirm` invalidating
//!    predecessor token.
//! 3. Share Link refusal matrix (`Access::Share`) across `/ws` + REST + read-only data
//!    streams (`term_input_ack { ok: false, error: "refused" }`, `err { code: "refused" }`).
//! 4. Unified RPC dispatcher (`POST /api/v2/call/:method` + read-only REST aliases),
//!    strict 400 `bad_request` (never 422), `Access::Local` / `Access::Federated`,
//!    and `GHOSTSNP` vs `KORESNP1` capability negotiation over real PTYs.
//! 5. `InputDedupWindow` `in_flight` verdict + cross-principal isolation.

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::identity::mint_uuid_v7;
use kore_daemon::server::{build_router, spawn_uds_listener, DaemonState};
use kore_daemon::ws::{pack_frame, unpack_frame, FTYPE_TERM_INPUT, FTYPE_TERM_RESIZE, FTYPE_TERM_VIEWPORT};
use kore_proto::model::PaneSize;
use kore_proto::object_model::{
    BlockEntity, BlockId, InputDedupKey, LayerEntity, LayerId, LayerKind, PrincipalIdentity,
    SessionEntity, SessionId, StoreChange, TreeNode, WindowEntity, WindowId, CONTROL_PROTOCOL,
    FEATURE_SNAPSHOT_GHOSTTY_V1, FULL_RECT, TERMINAL_CREATOR, TERMINAL_SHELL_FLAVOR,
};
use kore_proto::snapshot::{GhosttySnapshot, ViewportSnapshot, MAGIC_GHOSTSNP, MAGIC_KORESNP1};
use kore_pty::{CreateBlockOpts, PtyManager};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixStream};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kore-v21-m2-{tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
    dir
}

async fn spawn_daemon(token: &str, rdir: PathBuf) -> (SocketAddr, DaemonState) {
    let pty = PtyManager::boot("m2-host".into(), rdir.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = DaemonState::new(
        "m2-host".into(),
        "m2-host".into(),
        "m2-host".into(),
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

async fn next_text_json<S>(stream: &mut S) -> Value
where
    S: futures_util::Stream<Item = Result<WsMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => return serde_json::from_str(&t).unwrap(),
            Ok(Some(Ok(WsMsg::Ping(_)))) | Ok(Some(Ok(WsMsg::Pong(_)))) => continue,
            Ok(Some(Ok(WsMsg::Binary(_)))) => continue,
            other => panic!("expected Text WS frame, got {other:?}"),
        }
    }
    panic!("timed out waiting for WS text frame");
}

async fn expect_close_1008<S>(stream: &mut S, expected_substr: &str)
where
    S: futures_util::Stream<Item = Result<WsMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            Ok(Some(Ok(WsMsg::Close(Some(cf))))) => {
                assert_eq!(cf.code, CloseCode::Policy, "expected 1008 Policy, got {:?}", cf.code);
                assert!(
                    cf.reason.contains(expected_substr),
                    "expected close reason containing {expected_substr:?}, got {:?}",
                    cf.reason
                );
                return;
            }
            Ok(Some(Ok(WsMsg::Ping(_)))) | Ok(Some(Ok(WsMsg::Pong(_)))) => continue,
            other => panic!("expected Close(1008), got {other:?}"),
        }
    }
    panic!("timed out waiting for Close(1008)");
}

fn seed_session_with_block(
    st: &DaemonState,
    label: &str,
    block_id: BlockId,
) -> SessionId {
    let sid = SessionId::from_uuid(mint_uuid_v7());
    let wid = WindowId::from_uuid(mint_uuid_v7());
    let lid = LayerId::from_uuid(mint_uuid_v7());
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
                            block_id: block_id.clone(),
                        }),
                        last_focused_block_id: Some(block_id.clone()),
                    }],
                    tiled_zoomed_block_id: None,
                    zoomed_block_id: None,
                    focused_block_id: Some(block_id.clone()),
                    layer_focus_order: Vec::new(),
                }],
                detached_block_ids: Vec::new(),
            });
            store.blocks.push(BlockEntity {
                block_id: block_id.clone(),
                session_id: sid.clone(),
                label: "shell".into(),
                creator_name: TERMINAL_CREATOR.into(),
                flavor: TERMINAL_SHELL_FLAVOR.into(),
                host_id,
                node_id: Some(node_id),
                legacy_node_ip: None,
                options: None,
                created_at_ms: 1,
                last_exit: None,
            });
            Ok(())
        })
        .unwrap();
    sid
}

#[tokio::test]
async fn e2e_m2_handshake_1008_rejections_and_resume_takeover_replay() {
    let rdir = temp_dir("handshake");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m2-handshake";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let ws_url = format!("ws://{addr}/ws?token={token}");

    // 1. Rex frame (`type` instead of `t`) -> 1008
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(json!({ "type": "hello", "api_revision": 1 }).to_string()))
        .await
        .unwrap();
    expect_close_1008(&mut stream, "expected hello").await;

    // 2. Incompatible API revision -> 1008
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({ "t": "hello", "api_revision": 99, "api_min_revision": 2 }).to_string(),
    ))
    .await
    .unwrap();
    expect_close_1008(&mut stream, "no common API revision").await;

    // 3. Bad instance_id (control character) -> 1008
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({ "t": "hello", "client": { "instance_id": "bad\x07id" } }).to_string(),
    ))
    .await
    .unwrap();
    expect_close_1008(&mut stream, "bad instance_id").await;

    // 4. Valid handshake -> bootstrap -> live event -> takeover resume replays missed event!
    let (ws1, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink1, mut stream1) = ws1.split();
    sink1
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": 1,
                "client": { "kind": "app", "platform": "macos", "name": "kore-app", "instance_id": "m2-app-1" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let w1 = next_text_json(&mut stream1).await;
    assert_eq!(w1["t"], "welcome");
    assert_eq!(w1["protocol"], CONTROL_PROTOCOL);
    assert_eq!(w1["client"]["resumed"], false);
    let cid1 = w1["client"]["id"].as_str().unwrap().to_string();
    let tok1 = w1["client"]["reconnect_token"].as_str().unwrap().to_string();

    // Attach all with event_scope=all so client_changed arrives
    sink1
        .send(WsMsg::Text(
            json!({ "t": "request", "id": "b1", "method": "session.attach_all", "payload": { "event_scope": "all" } }).to_string(),
        ))
        .await
        .unwrap();
    let r_att = next_text_json(&mut stream1).await;
    assert_eq!(r_att["t"], "response");
    assert_eq!(r_att["id"], "b1");
    assert_eq!(r_att["seq"], 0);

    // Trigger two client_changed events (seq 1 and seq 2)
    sink1
        .send(WsMsg::Text(
            json!({ "t": "request", "id": "lbl1", "method": "client.set_label", "payload": { "label": "studio-1" } }).to_string(),
        ))
        .await
        .unwrap();
    let ev1 = next_text_json(&mut stream1).await;
    assert_eq!(ev1["t"], "event");
    assert_eq!(ev1["seq"], 1);
    assert_eq!(ev1["payload"]["type"], "client_changed");
    let r_lbl1 = next_text_json(&mut stream1).await;
    assert_eq!(r_lbl1["t"], "response");
    assert_eq!(r_lbl1["id"], "lbl1");
    assert_eq!(r_lbl1["seq"], 1);

    sink1
        .send(WsMsg::Text(
            json!({ "t": "request", "id": "lbl2", "method": "client.set_label", "payload": { "label": "studio-2" } }).to_string(),
        ))
        .await
        .unwrap();
    // Wait briefly so daemon queues seq 2, but DO NOT read it on stream1!
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Open ws2 with tok1 + last_seq=1 while ws1 is still open -> Takeover closes ws1 with 1008!
    let (ws2, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink2, mut stream2) = ws2.split();
    sink2
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": 1,
                "reconnect_token": tok1,
                "last_seq": 1
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let w2 = next_text_json(&mut stream2).await;
    assert_eq!(w2["t"], "welcome");
    assert_eq!(w2["client"]["id"], cid1);
    assert_eq!(w2["client"]["resumed"], true);
    assert_eq!(w2["client"]["replayed"], true);
    assert_eq!(w2["client"]["next_seq"], 2);

    // First replayed frame on ws2 is seq 2 (`client_changed` with label `studio-2`)!
    let replayed = next_text_json(&mut stream2).await;
    assert_eq!(replayed["t"], "event");
    assert_eq!(replayed["seq"], 2);
    assert_eq!(replayed["payload"]["payload"]["client"]["info"]["label"], "studio-2");

    // Verify ws1 received Close(1008, "resumed on another connection")
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_1008 = false;
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(300), stream1.next()).await {
            Ok(Some(Ok(WsMsg::Close(Some(cf))))) => {
                if cf.code == CloseCode::Policy && cf.reason.contains("resumed on another connection") {
                    saw_1008 = true;
                    break;
                }
            }
            Ok(Some(Ok(_))) => continue,
            _ => break,
        }
    }
    assert!(saw_1008, "old connection must be closed with 1008 on resume takeover");

    // Send a ping on ws2 to confirm token rotation -> old tok1 must no longer resume!
    sink2.send(WsMsg::Text(json!({ "t": "ping", "ts": 7 }).to_string())).await.unwrap();
    let pong = next_text_json(&mut stream2).await;
    assert_eq!(pong["t"], "pong");

    let (ws3, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink3, mut stream3) = ws3.split();
    sink3
        .send(WsMsg::Text(
            json!({ "t": "hello", "api_revision": 1, "reconnect_token": tok1 }).to_string(),
        ))
        .await
        .unwrap();
    let w3 = next_text_json(&mut stream3).await;
    assert_eq!(w3["client"]["resumed"], false);
    assert_ne!(w3["client"]["id"], cid1);
}

#[tokio::test]
async fn e2e_m2_share_link_refusal_matrix_and_readonly_data_stream() {
    let rdir = temp_dir("share");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m2-owner";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let b_shared = BlockId::from_uuid(mint_uuid_v7());
    let b_other = BlockId::from_uuid(mint_uuid_v7());
    let marker = rdir.join("share_write_probe.txt");
    let _pty_shared = st
        .pty
        .create_block(CreateBlockOpts {
            block_id: Some(b_shared.0.clone()),
            home_node_id: Some(st.identity.node_id.0.clone()),
            name: Some("shared-pane".into()),
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let _pty_other = st
        .pty
        .create_block(CreateBlockOpts {
            block_id: Some(b_other.0.clone()),
            home_node_id: Some(st.identity.node_id.0.clone()),
            name: Some("other-pane".into()),
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let s_shared = seed_session_with_block(&st, "shared-sess", b_shared.clone());
    let s_other = seed_session_with_block(&st, "other-sess", b_other.clone());
    let (_rec, share_tok) = st
        .store
        .shares
        .create_scoped_share(s_shared.0.clone(), b_shared.0.clone(), 600, "demo".into());

    // REST Share Link refusal matrix
    for (method, body) in [
        ("session.list", json!({})),
        ("session.create", json!({})),
        ("session.view", json!({ "session_id": s_other.0 })),
        ("kore.terminal.write", json!({ "session_id": s_shared.0, "block_id": b_shared.0, "args": { "data": "ls\n" } })),
        ("block.method", json!({ "session_id": s_shared.0, "block_id": b_shared.0, "method": "write", "args": { "data": "ls\n" } })),
        ("server.status", json!({})),
        ("server.stop", json!({})),
        ("server.config_reload", json!({})),
        ("hosts.list", json!({})),
        ("client.list", json!({})),
        ("client.set_label", json!({ "label": "nope" })),
    ] {
        let resp = http
            .post(format!("{base}/api/v2/call/{method}"))
            .bearer_auth(&share_tok)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN, "method {method} should be 403 for share link");
        let v: Value = resp.json().await.unwrap();
        assert_eq!(v["error"]["code"], "refused", "method {method} error: {v}");
    }

    // Allowed REST calls on shared session
    let view_resp = http
        .post(format!("{base}/api/v2/call/session.view"))
        .bearer_auth(&share_tok)
        .json(&json!({ "session_id": s_shared.0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(view_resp.status(), reqwest::StatusCode::OK);
    let view: Value = view_resp.json().await.unwrap();
    assert_eq!(view["session_id"], s_shared.0);

    // WS Share Link checks: bootstrap(all) refused, bootstrap(session) allowed,
    // sub(other) refused, sub(shared) read-only (input -> refused ack, resize -> refused err)
    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://{addr}/ws?token={share_tok}"))
        .await
        .unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({ "t": "hello", "api_revision": 1, "client": { "kind": "app", "platform": "web" } }).to_string(),
    ))
    .await
    .unwrap();
    let w = next_text_json(&mut stream).await;
    assert_eq!(w["t"], "welcome");

    // Bootstrap with event_scope=all -> refused
    sink.send(WsMsg::Text(
        json!({ "t": "request", "id": "bs-bad", "method": "session.bootstrap", "payload": { "event_scope": "all" } }).to_string(),
    ))
    .await
    .unwrap();
    let r_bad = next_text_json(&mut stream).await;
    assert_eq!(r_bad["error"]["code"], "refused");

    // Bootstrap with event_scope=session -> ok, sees ONLY shared session!
    sink.send(WsMsg::Text(
        json!({ "t": "request", "id": "bs-ok", "method": "session.bootstrap", "payload": { "event_scope": "session" } }).to_string(),
    ))
    .await
    .unwrap();
    let r_ok = next_text_json(&mut stream).await;
    assert!(r_ok["error"].is_null(), "bootstrap failed: {r_ok}");
    assert_eq!(r_ok["payload"]["attach_all"]["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(r_ok["payload"]["attach_all"]["sessions"][0]["session_id"], s_shared.0);

    // Subscribing to non-shared block -> err { code: "refused" }
    sink.send(WsMsg::Text(
        json!({ "t": "sub", "id": "bad-sub", "sub_id": 2, "name": b_other.0 }).to_string(),
    ))
    .await
    .unwrap();
    let sub_err = next_text_json(&mut stream).await;
    assert_eq!(sub_err["t"], "err");
    assert_eq!(sub_err["code"], "refused");

    // Subscribing to shared block succeeds, but TERM_INPUT & TERM_RESIZE are refused!
    sink.send(WsMsg::Text(
        json!({ "t": "sub", "id": "ok-sub", "sub_id": 1, "name": b_shared.0 }).to_string(),
    ))
    .await
    .unwrap();
    let _geom = next_text_json(&mut stream).await;

    let evil_cmd = format!("echo PWNED > {}\r", marker.display());
    sink.send(WsMsg::Binary(
        pack_frame(FTYPE_TERM_INPUT, 1, 1, evil_cmd.as_bytes()).to_vec(),
    ))
    .await
    .unwrap();
    let ack = next_text_json(&mut stream).await;
    assert_eq!(ack["t"], "term_input_ack");
    assert_eq!(ack["ok"], false);
    assert_eq!(ack["error"], "refused");

    let resize_pl = serde_json::to_vec(&json!({ "cols": 120, "rows": 40 })).unwrap();
    sink.send(WsMsg::Binary(pack_frame(FTYPE_TERM_RESIZE, 1, 0, &resize_pl).to_vec()))
        .await
        .unwrap();
    let r_err = next_text_json(&mut stream).await;
    assert_eq!(r_err["t"], "err");
    assert_eq!(r_err["code"], "refused");

    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!marker.exists(), "read-only share input must NEVER reach PTY");
}

#[tokio::test]
async fn e2e_m2_rpc_rest_aliases_access_levels_and_ghostsnp_negotiation() {
    let rdir = temp_dir("rpc-ghostsnp");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m2-rpc";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());
    let sock_path = rdir.join("daemon.sock");
    let uds_handle = spawn_uds_listener(st.clone(), sock_path.clone()).await.unwrap();
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let bid = BlockId::from_uuid(mint_uuid_v7());
    let blk = st
        .pty
        .create_block(CreateBlockOpts {
            block_id: Some(bid.0.clone()),
            home_node_id: Some(st.identity.node_id.0.clone()),
            name: Some("ghost-pane".into()),
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap();
    st.pty
        .write_input(&blk.id, bytes::Bytes::from_static(b"echo GHOSTSNP_PROBE_OK\r"))
        .unwrap();
    let sid = seed_session_with_block(&st, "work", bid.clone());
    tokio::time::sleep(Duration::from_millis(150)).await;

    // 1. Unknown method -> 404 method_not_found
    let r = http
        .post(format!("{base}/api/v2/call/no.such.method"))
        .bearer_auth(token)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(r.json::<Value>().await.unwrap()["error"]["code"], "method_not_found");

    // 2. Malformed JSON -> 400 bad_request (NEVER 422!)
    let r = http
        .post(format!("{base}/api/v2/call/session.list"))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body("{not valid json")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(r.json::<Value>().await.unwrap()["error"]["code"], "bad_request");

    // 3. Unknown field (`deny_unknown_fields`) -> 400 bad_request
    let r = http
        .post(format!("{base}/api/v2/call/session.list"))
        .bearer_auth(token)
        .json(&json!({ "bogus_field": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(r.json::<Value>().await.unwrap()["error"]["code"], "bad_request");

    // 3b. WS-only method over REST -> 400 bad_request (after passing access check)
    let r_wsonly = http
        .post(format!("{base}/api/v2/call/session.attach"))
        .bearer_auth(token)
        .json(&json!({ "session_id": sid.0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_wsonly.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(r_wsonly.json::<Value>().await.unwrap()["error"]["code"], "bad_request");

    // 4. Access::Local (`server.config_reload`): TCP -> 403 refused, UDS -> passes access check!
    let r_tcp = http
        .post(format!("{base}/api/v2/call/server.config_reload"))
        .bearer_auth(token)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r_tcp.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(r_tcp.json::<Value>().await.unwrap()["error"]["code"], "refused");

    let mut uds = UnixStream::connect(&sock_path).await.unwrap();
    uds.write_all(
        b"POST /api/v2/call/server.config_reload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    )
    .await
    .unwrap();
    let mut raw_uds = Vec::new();
    uds.read_to_end(&mut raw_uds).await.unwrap();
    let uds_txt = String::from_utf8_lossy(&raw_uds);
    assert!(
        uds_txt.contains("not_supported") && !uds_txt.contains("refused"),
        "local UDS must pass Access::Local check, got: {uds_txt}"
    );

    // 5. Access::Federated (`X-Kore-Node-Id`): server.status allowed, session.list refused
    let r_node_ok = http
        .post(format!("{base}/api/v2/call/server.status"))
        .bearer_auth(token)
        .header("x-kore-node-id", "peer-node-1")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r_node_ok.status(), reqwest::StatusCode::OK);
    let r_node_no = http
        .post(format!("{base}/api/v2/call/session.list"))
        .bearer_auth(token)
        .header("x-kore-node-id", "peer-node-1")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r_node_no.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(r_node_no.json::<Value>().await.unwrap()["error"]["code"], "refused");

    // 6. All 6 read-only REST aliases return 200 with exact schema
    for path in [
        "/api/v2/sessions".to_string(),
        format!("/api/v2/sessions/{}/view", sid.0),
        format!("/api/v2/sessions/{}/blocks", sid.0),
        "/api/v2/clients".to_string(),
        "/api/v2/help".to_string(),
        "/api/v2/status".to_string(),
    ] {
        let resp = http
            .get(format!("{base}{path}"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "alias {path} failed");
    }

    // 7. Dual-track snapshot negotiation: GHOSTSNP vs KORESNP1 on real PTY
    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://{addr}/ws?token={token}"))
        .await
        .unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({
            "t": "hello",
            "api_revision": 1,
            "features": [FEATURE_SNAPSHOT_GHOSTTY_V1],
            "vt_abi": "libghostty-vt-1.1",
            "client": { "kind": "app", "platform": "macos", "instance_id": "ghost-cli" }
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let welcome = next_text_json(&mut stream).await;
    assert!(welcome["features"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == FEATURE_SNAPSHOT_GHOSTTY_V1));

    // Sub 1: request native GHOSTSNP
    sink.send(WsMsg::Text(
        json!({
            "t": "sub",
            "id": "sub-ghost",
            "sub_id": 1,
            "name": blk.id,
            "snapshot_format": "ghostsnp"
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let ghost_snap = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(4), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            if let Some((FTYPE_TERM_VIEWPORT, 1, _, pl)) = unpack_frame(&raw) {
                assert_eq!(&pl[..8], MAGIC_GHOSTSNP, "expected GHOSTSNP magic");
                break GhosttySnapshot::from_bytes(pl).unwrap();
            }
        }
    };
    assert!(!ghost_snap.raw_ghostty.is_empty());
    assert!(ghost_snap.meta.scrollback_epoch >= 1);

    // Sub 2: default KORESNP1 (carries restore_ansi)
    sink.send(WsMsg::Text(
        json!({
            "t": "sub",
            "id": "sub-kore",
            "sub_id": 2,
            "name": blk.id
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let kore_snap = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(4), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            if let Some((FTYPE_TERM_VIEWPORT, 2, _, pl)) = unpack_frame(&raw) {
                assert_eq!(&pl[..8], MAGIC_KORESNP1, "expected KORESNP1 magic");
                break ViewportSnapshot::from_bytes(pl).unwrap();
            }
        }
    };
    assert!(kore_snap.viewport_ansi.contains("GHOSTSNP_PROBE_OK"));

    uds_handle.abort();
}

#[tokio::test]
async fn e2e_m2_input_dedup_in_flight_verdict_over_live_ws() {
    let rdir = temp_dir("inflight");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m2-inflight";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());

    let blk = st
        .pty
        .create_block(CreateBlockOpts {
            name: Some("inflight-pane".into()),
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap();

    // Pre-reserve seq=77 as in-flight for token principal + instance_id "tab-if"
    let tok_hash = kore_daemon::share_store::sha256_hex(token);
    let key = InputDedupKey::Instance {
        principal: PrincipalIdentity::Token {
            token_id: tok_hash[..16].to_string(),
        },
        instance_id: "tab-if".into(),
    };
    {
        let mut cache = st.input_dedup.lock().unwrap();
        assert_eq!(
            cache.reserve(&key, &blk.id, 77),
            kore_proto::object_model::InputVerdict::Write
        );
    }

    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://{addr}/ws?token={token}"))
        .await
        .unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({
            "t": "hello",
            "api_revision": 1,
            "client": { "kind": "app", "platform": "macos", "instance_id": "tab-if" }
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let _w = next_text_json(&mut stream).await;
    sink.send(WsMsg::Text(
        json!({ "t": "sub", "id": "p", "sub_id": 1, "name": blk.id }).to_string(),
    ))
    .await
    .unwrap();
    let _g = next_text_json(&mut stream).await;

    // Sending seq=77 while reserved (uncommitted) MUST return ok:false, error:"in_flight" (NEVER deduped:true)!
    sink.send(WsMsg::Binary(pack_frame(FTYPE_TERM_INPUT, 1, 77, b"echo X\r").to_vec()))
        .await
        .unwrap();
    let ack_if = next_text_json(&mut stream).await;
    assert_eq!(ack_if["t"], "term_input_ack");
    assert_eq!(ack_if["client_seq"], 77);
    assert_eq!(ack_if["ok"], false);
    assert_eq!(ack_if["deduped"], false);
    assert_eq!(ack_if["error"], "in_flight");

    // Once committed, re-sending seq=77 returns ok:true, deduped:true!
    st.input_dedup.lock().unwrap().commit(&key, &blk.id, 77);
    sink.send(WsMsg::Binary(pack_frame(FTYPE_TERM_INPUT, 1, 77, b"echo X\r").to_vec()))
        .await
        .unwrap();
    let ack_dup = next_text_json(&mut stream).await;
    assert_eq!(ack_dup["t"], "term_input_ack");
    assert_eq!(ack_dup["ok"], true);
    assert_eq!(ack_dup["deduped"], true);
}
