//! End-to-end tests for Kore v2 daemon core:
//! 1. Unified `/ws` v2 (`KORESNP1`, lazy `TERM_SCROLLBACK_REQ`, delta resume, `ui_prompt`/`open_url` broadcast)
//! 2. Immortal C99 PTY shim survives full daemon restart
//! 3. Local `0600` UDS auth-free access + TCP anti-spoof enforcement
//! 4. Real Tokio TCP tunnel forwarding (`POST /api/v2/tunnels`) with live byte counters
//! 5. Dynamic `POST /api/v2/remote/start` & `stop` against live `kore-relay`

mod common;

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::server::{build_router, spawn_uds_listener, DaemonState};
use kore_daemon::ws::{
    pack_frame, unpack_frame, FTYPE_TERM_DATA, FTYPE_TERM_INPUT, FTYPE_TERM_RESUME_ACK,
    FTYPE_TERM_EVENT, FTYPE_TERM_SCROLLBACK, FTYPE_TERM_SCROLLBACK_REQ, FTYPE_TERM_VIEWPORT,
};
use kore_proto::model::{BlockStatus, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::wire::{ScrollbackChunk, ScrollbackRequest};
use kore_pty::{CreateBlockOpts, PtyManager};
use kore_pty::store::{StoredBlockMeta, VtStore};
use kore_relay::{build_router as build_relay_router, RelayState};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_runtime_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kore-v2-e2e-{tag}-{}", &Uuid::new_v4().simple().to_string()[..8]));
    kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
    dir
}

async fn spawn_test_daemon(host_id: &str, token: &str, runtime_dir: std::path::PathBuf) -> (SocketAddr, DaemonState) {
    let pty = PtyManager::boot(host_id.to_string(), runtime_dir.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = DaemonState::new(
        host_id.to_string(), host_id.to_string(), "test-host".into(), "127.0.0.1".into(),
        addr.port(), token.to_string(), None, None, pty, &runtime_dir,
    );
    let app = build_router(state.clone());
    tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
    (addr, state)
}

fn sh_opts(name: &str, cols: u16, rows: u16) -> CreateBlockOpts {
    CreateBlockOpts {
        name: Some(name.into()),
        session_id: None,
        cwd: Some("/tmp".into()),
        command: Some(vec!["/bin/sh".into()]),
        size: Some(PaneSize::clamped(cols, rows, cols * 8, rows * 16)),
        env: Vec::new(),
        ephemeral: false,
        ..Default::default()
    }
}

fn collect_layout_leaf_ids(node: &Value, out: &mut Vec<String>) {
    if let Some(id) = node.get("block_id").and_then(Value::as_str) {
        out.push(id.to_string());
        return;
    }
    if let Some(a) = node.get("a") {
        collect_layout_leaf_ids(a, out);
    }
    if let Some(b) = node.get("b") {
        collect_layout_leaf_ids(b, out);
    }
}

#[tokio::test]
async fn e2e_ws_v2_koresnp1_lazy_scrollback_delta_and_broadcast() {
    let rdir = temp_runtime_dir("ws2");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-ws2-test";
    let (addr, state) = spawn_test_daemon("host-ws2", token, rdir.clone()).await;
    guard.track(state.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let blk = state.pty.create_block(sh_opts("bench", 100, 30)).await.unwrap();
    state.pty.write_input(
        &blk.id,
        bytes::Bytes::from_static(
            b"i=1; while [ $i -le 1800 ]; do printf '\\033[38;5;209mLINE-%04d\\033[0m Kore v2 payload\\n' $i; i=$((i+1)); done; echo BURST_DONE_1800\r",
        ),
    ).unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let cap = state.pty.capture(&blk.id, 30, false, true).unwrap_or_default();
        if cap.contains("BURST_DONE_1800") { break; }
        assert!(Instant::now() < deadline, "timed out waiting for burst; screen:\n{cap}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://{addr}/ws?token={token}")).await.unwrap();
    let (mut sink, mut stream) = ws.split();

    let hello: Value = match stream.next().await.unwrap().unwrap() {
        WsMsg::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected hello text, got {other:?}"),
    };
    assert_eq!(hello["t"], "hello");
    assert_eq!(hello["proto"], 2);
    assert_eq!(hello["host_id"], "host-ws2");

    let t0 = Instant::now();
    sink.send(WsMsg::Text(json!({
        "t": "sub", "id": "tab-bench", "sub_id": 7, "name": blk.name, "since_seq": 0, "want_scrollback": false
    }).to_string())).await.unwrap();

    let (vp, raw_len, ttff) = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
            if let Some((FTYPE_TERM_VIEWPORT, 7, _, payload)) = unpack_frame(&raw) {
                assert!(payload.starts_with(b"KORESNP1"));
                break (ViewportSnapshot::from_bytes(payload).unwrap(), payload.len(), t0.elapsed());
            }
        }
    };
    assert!(raw_len < 16_384, "viewport snapshot too big: {raw_len}");
    assert!(ttff < Duration::from_millis(250), "TTFF too high: {ttff:?}");
    assert!(vp.scrollback_lines >= 1500);
    assert!(vp.scrollback_epoch >= 1);
    assert!(vp.viewport_ansi.contains("BURST_DONE_1800"));

    // Lazy scrollback pagination (0x07 -> 0x06) with monotonic base_line & epoch
    let req = serde_json::to_vec(&ScrollbackRequest {
        before_line: None,
        count: 100,
        epoch: Some(vp.scrollback_epoch),
    })
    .unwrap();
    sink.send(WsMsg::Binary(pack_frame(FTYPE_TERM_SCROLLBACK_REQ, 7, 0, &req).to_vec())).await.unwrap();
    let chunk = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
            if let Some((FTYPE_TERM_SCROLLBACK, 7, _, pl)) = unpack_frame(&raw) {
                break serde_json::from_slice::<ScrollbackChunk>(pl).unwrap();
            }
        }
    };
    assert_eq!(chunk.lines.len(), 100);
    assert!(chunk.total_lines >= 1500);
    assert_eq!(chunk.epoch, vp.scrollback_epoch);
    assert_eq!(chunk.base_line, vp.scrollback_base_line);

    // Stale epoch request returns empty lines with the current epoch so clients invalidate cache.
    let stale_req = serde_json::to_vec(&ScrollbackRequest {
        before_line: None,
        count: 50,
        epoch: Some(vp.scrollback_epoch + 99),
    })
    .unwrap();
    sink.send(WsMsg::Binary(pack_frame(FTYPE_TERM_SCROLLBACK_REQ, 7, 0, &stale_req).to_vec())).await.unwrap();
    let stale_chunk = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
            if let Some((FTYPE_TERM_SCROLLBACK, 7, _, pl)) = unpack_frame(&raw) {
                break serde_json::from_slice::<ScrollbackChunk>(pl).unwrap();
            }
        }
    };
    assert_eq!(stale_chunk.epoch, vp.scrollback_epoch);
    assert!(stale_chunk.lines.is_empty());

    // Pause -> write -> Resume(since_seq) => zero-wipe TERM_RESUME_ACK + delta
    sink.send(WsMsg::Text(json!({ "t": "term_pause", "id": "tab-bench" }).to_string())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    state.pty.write_input(&blk.id, bytes::Bytes::from_static(b"echo DELTA_RESUME_OK\r")).unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    sink.send(WsMsg::Text(json!({ "t": "term_resume", "id": "tab-bench", "since_seq": vp.seq }).to_string())).await.unwrap();

    let (mut saw_ack, mut ack_seq, mut delta_buf) = (false, 0u64, String::new());
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if let Ok(Some(Ok(WsMsg::Binary(raw)))) = tokio::time::timeout(Duration::from_millis(400), stream.next()).await {
            if let Some((ftype, 7, seq, pl)) = unpack_frame(&raw) {
                if ftype == FTYPE_TERM_RESUME_ACK {
                    saw_ack = true;
                    ack_seq = seq;
                    let ack: Value = serde_json::from_slice(pl).unwrap();
                    assert_eq!(ack["resumed"], true);
                    assert!(ack.get("seq").is_none(), "resume watermark must live in the binary header");
                    assert!(ack["delta_bytes"].as_u64().unwrap_or(0) > 0, "non-empty delta resume must advertise delta_bytes > 0");
                }
                else if ftype == FTYPE_TERM_DATA {
                    delta_buf.push_str(&String::from_utf8_lossy(pl));
                    if saw_ack && delta_buf.contains("DELTA_RESUME_OK") { break; }
                }
            }
        }
    }
    assert!(saw_ack && ack_seq > vp.seq && delta_buf.contains("DELTA_RESUME_OK"));

    // A cursor ahead of the daemon head is not resumable: the daemon must signal
    // a single `seq_gap` strictly BEFORE the replacement viewport snapshot.
    sink.send(WsMsg::Text(json!({
        "t": "term_resume", "id": "tab-bench", "since_seq": u64::MAX / 4
    }).to_string())).await.unwrap();
    let (mut gap_count, mut saw_viewport) = (0usize, false);
    let gap_end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < gap_end && !(gap_count > 0 && saw_viewport) {
        if let Ok(Some(Ok(WsMsg::Binary(raw)))) = tokio::time::timeout(Duration::from_millis(400), stream.next()).await {
            if let Some((FTYPE_TERM_EVENT, 7, gap_seq, pl)) = unpack_frame(&raw) {
                let ev: Value = serde_json::from_slice(pl).unwrap();
                if ev["type"] == "seq_gap" {
                    assert!(!saw_viewport, "seq_gap must arrive BEFORE TERM_VIEWPORT, never after");
                    assert_eq!(ev["reason"], "since_seq_unavailable");
                    assert_eq!(gap_seq, ev["seq"]);
                    gap_count += 1;
                }
            }
            if let Some((FTYPE_TERM_VIEWPORT, 7, vp_seq, _)) = unpack_frame(&raw) {
                assert!(gap_count == 1, "expected exactly one seq_gap before TERM_VIEWPORT");
                assert!(vp_seq >= vp.seq);
                saw_viewport = true;
            }
        }
    }
    assert!(gap_count == 1 && saw_viewport, "ahead cursor must emit one seq_gap followed by a viewport snapshot");
    // Confirm no trailing duplicate `seq_gap` arrives after `TERM_VIEWPORT`.
    let drain_end = Instant::now() + Duration::from_millis(150);
    while Instant::now() < drain_end {
        if let Ok(Some(Ok(WsMsg::Binary(raw)))) = tokio::time::timeout(Duration::from_millis(50), stream.next()).await {
            if let Some((FTYPE_TERM_EVENT, 7, _, pl)) = unpack_frame(&raw) {
                if let Ok(ev) = serde_json::from_slice::<Value>(pl) {
                    assert_ne!(ev["type"], "seq_gap", "must not emit duplicate seq_gap after TERM_VIEWPORT");
                }
            }
        }
    }

    // Broadcast delivery of ui_prompt & open_url on Tier 0
    http.post(format!("{base}/api/v2/ui-prompt")).bearer_auth(token)
        .json(&json!({ "title": "Confirm", "message": "Ship v2?", "kind": "confirm" }))
        .send().await.unwrap().error_for_status().unwrap();
    http.post(format!("{base}/api/v2/open-url")).bearer_auth(token)
        .json(&json!({ "url": "https://kore.local/report" }))
        .send().await.unwrap().error_for_status().unwrap();

    let (mut saw_prompt, mut saw_open) = (false, false);
    let b_end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < b_end && !(saw_prompt && saw_open) {
        if let Ok(Some(Ok(WsMsg::Text(t)))) = tokio::time::timeout(Duration::from_millis(400), stream.next()).await {
            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                if v["t"] == "ui_prompt" && v["message"] == "Ship v2?" { saw_prompt = true; }
                if v["t"] == "open_url" && v["url"] == "https://kore.local/report" { saw_open = true; }
            }
        }
    }
    assert!(saw_prompt && saw_open);

    let _ = state.pty.kill_block(&blk.id);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_immortal_shim_survives_daemon_restart() {
    let rdir = temp_runtime_dir("immortal");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let pty1 = PtyManager::boot("host-imm".into(), rdir.clone()).await.unwrap();
    guard.track(pty1.clone());
    let blk = pty1.create_block(sh_opts("imm", 80, 24)).await.unwrap();
    let orig_pid = blk.pid.expect("live shim pid");
    pty1.write_input(&blk.id, bytes::Bytes::from_static(b"IMM_TOKEN=survived_9876\r")).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    pty1.flush_checkpoints();
    drop(pty1);
    tokio::time::sleep(Duration::from_millis(150)).await;

    let pty2 = PtyManager::boot("host-imm".into(), rdir.clone()).await.unwrap();
    guard.track(pty2.clone());
    let found = pty2.list_blocks().into_iter().find(|b| b.id == blk.id).expect("block must survive restart");
    assert_eq!(found.status, BlockStatus::Running);
    assert_eq!(found.pid, Some(orig_pid));

    pty2.write_input(&blk.id, bytes::Bytes::from_static(b"echo MARK=$IMM_TOKEN\r")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ok = false;
    while Instant::now() < deadline {
        if pty2.capture(&blk.id, 30, false, false).unwrap_or_default().contains("MARK=survived_9876") {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(ok, "re-attached live shell must preserve env across daemon restart");
    let _ = pty2.kill_block(&blk.id);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_uds_auth_free_and_real_tcp_tunnels() {
    let rdir = temp_runtime_dir("uds-tun");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-uds-secret";
    let (addr, state) = spawn_test_daemon("host-uds", token, rdir.clone()).await;
    guard.track(state.pty.clone());
    let sock_path = rdir.join("daemon.sock");
    let uds_task = spawn_uds_listener(state.clone(), sock_path.clone()).await.unwrap();

    let dir_mode = std::fs::metadata(&rdir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let mut uds = UnixStream::connect(&sock_path).await.unwrap();
    uds.write_all(b"GET /api/v2/host HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut resp_bytes = Vec::new();
    uds.read_to_end(&mut resp_bytes).await.unwrap();
    let resp_str = String::from_utf8_lossy(&resp_bytes);
    assert!(resp_str.starts_with("HTTP/1.1 200") && resp_str.contains("\"host_id\":\"host-uds\""));

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");
    let r_unauth = http.get(format!("{base}/api/v2/host")).header("x-kore-local-uds", "spoof").send().await.unwrap();
    assert_eq!(r_unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = echo.accept().await {
            tokio::spawn(async move {
                let mut b = [0u8; 256];
                if let Ok(n) = s.read(&mut b).await { let _ = s.write_all(&b[..n]).await; }
            });
        }
    });

    let created: Value = http.post(format!("{base}/api/v2/tunnels")).bearer_auth(token)
        .json(&json!({ "action": "create", "listen_port": 0, "target_host": "127.0.0.1", "target_port": echo_port }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let tun_id = created["tunnel"]["id"].as_str().unwrap().to_string();
    let listen_port = created["tunnel"]["listen_port"].as_u64().unwrap() as u16;

    let mut client = TcpStream::connect(("127.0.0.1", listen_port)).await.unwrap();
    client.write_all(b"ping-v2-tun").await.unwrap();
    let mut got = [0u8; 11];
    client.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"ping-v2-tun");
    drop(client);

    let listed: Value = http.get(format!("{base}/api/v2/tunnels")).bearer_auth(token).send().await.unwrap().json().await.unwrap();
    assert!(listed["tunnels"][0]["bytes_tx"].as_u64().unwrap() >= 11);
    assert!(listed["tunnels"][0]["bytes_rx"].as_u64().unwrap() >= 11);

    let deleted: Value = http.post(format!("{base}/api/v2/tunnels")).bearer_auth(token)
        .json(&json!({ "action": "delete", "id": tun_id }))
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(deleted["ok"], true);
    assert!(deleted["tunnels"].as_array().unwrap().is_empty());

    uds_task.abort();
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_dynamic_relay_start_stop_and_ws_roundtrip() {
    let rdir = temp_runtime_dir("relay-dyn");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-relay-dyn";
    let (addr, state) = spawn_test_daemon("node-intranet", token, rdir.clone()).await;
    guard.track(state.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let relay_state = RelayState::new(token.into());
    let relay_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_port = relay_l.local_addr().unwrap().port();
    let relay_app = build_relay_router(relay_state.clone());
    tokio::spawn(async move { let _ = axum::serve(relay_l, relay_app).await; });

    let st0: Value = http.get(format!("{base}/api/v2/remote/status")).bearer_auth(token).send().await.unwrap().json().await.unwrap();
    assert_eq!(st0["running"], false);

    let st1: Value = http.post(format!("{base}/api/v2/remote/start")).bearer_auth(token)
        .json(&json!({ "relay_url": format!("ws://127.0.0.1:{relay_port}"), "relay_token": token }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(st1["running"], true);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let cur: Value = http.get(format!("{base}/api/v2/remote/status")).bearer_auth(token).send().await.unwrap().json().await.unwrap();
        if cur["connected"] == true && relay_state.list_hosts().iter().any(|h| h.host_id == "node-intranet") { break; }
        assert!(Instant::now() < deadline, "relay never connected: {cur}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let blk = state.pty.create_block(sh_opts("via-relay", 80, 24)).await.unwrap();
    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://127.0.0.1:{relay_port}/ws/client/node-intranet?token={token}")).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    let _ = stream.next().await;

    sink.send(WsMsg::Text(json!({ "t": "sub", "id": "r1", "sub_id": 3, "name": blk.name, "since_seq": 0 }).to_string())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    sink.send(WsMsg::Binary(pack_frame(FTYPE_TERM_INPUT, 3, 1, b"echo RELAY_DYN_OK_77\r").to_vec())).await.unwrap();

    let mut out = String::new();
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        if let Ok(Some(Ok(WsMsg::Binary(raw)))) = tokio::time::timeout(Duration::from_millis(400), stream.next()).await {
            if let Some((FTYPE_TERM_DATA, 3, _, pl)) = unpack_frame(&raw) {
                out.push_str(&String::from_utf8_lossy(pl));
                if out.contains("RELAY_DYN_OK_77") { break; }
            }
        }
    }
    assert!(out.contains("RELAY_DYN_OK_77"), "tunneled output missing marker; got {out:?}");

    let st2: Value = http.post(format!("{base}/api/v2/remote/stop")).bearer_auth(token).send().await.unwrap().json().await.unwrap();
    assert_eq!(st2["running"], false);
    assert_eq!(st2["connected"], false);

    let _ = state.pty.kill_block(&blk.id);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_authoritative_layout_tree_ops_and_ws_broadcast() {
    let rdir = temp_runtime_dir("layout-tree");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-layout-v2";
    let (addr, state) = spawn_test_daemon("host-layout", token, rdir.clone()).await;
    guard.track(state.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://{addr}/ws?token={token}")).await.unwrap();
    let (_sink, mut stream) = ws.split();
    let _ = stream.next().await; // hello

    async fn wait_layout_ev<S>(stream: &mut S, expect_rev: u64) -> Value
    where
        S: futures_util::Stream<Item = Result<WsMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
    {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if let Ok(Some(Ok(WsMsg::Text(t)))) = tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    if v["t"] == "layout_tree" && v["tree"]["revision"].as_u64() == Some(expect_rev) {
                        return v["tree"].clone();
                    }
                }
            }
        }
        panic!("timed out waiting for WS layout_tree event rev={expect_rev}");
    }

    // Initial empty tree
    let t0: Value = http.get(format!("{base}/api/v2/layout/tree")).bearer_auth(token)
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(t0["ok"], true);
    assert!(t0["tree"]["root"].is_null());

    // Generic block creation and wake must stay synchronized with the layout tree.
    let created: Value = http.post(format!("{base}/api/v2/blocks")).bearer_auth(token)
        .json(&json!({ "name": "direct-a", "cwd": "/tmp", "provider": "shell" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(created["ok"], true);
    let direct = created["entity_id"].as_str().unwrap().to_string();
    let direct_tree: Value = http.get(format!("{base}/api/v2/layout/tree")).bearer_auth(token)
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(direct_tree["tree"]["focused_block"], direct);
    let _ = wait_layout_ev(&mut stream, direct_tree["tree"]["revision"].as_u64().unwrap()).await;

    let del_direct = http.delete(format!("{base}/api/v2/blocks/{direct}")).bearer_auth(token)
        .send().await.unwrap();
    assert!(del_direct.status().is_success());
    let after_direct_del: Value = http.get(format!("{base}/api/v2/layout/tree")).bearer_auth(token)
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert!(after_direct_del["tree"]["root"].is_null());

    // 1. Auto-spawn first block via split on empty tree
    let s1: Value = http.post(format!("{base}/api/v2/layout/split")).bearer_auth(token)
        .json(&json!({ "cwd": "/tmp", "name": "pane-a" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(s1["ok"], true);
    let b1 = s1["block_id"].as_str().unwrap().to_string();
    assert_eq!(s1["created_block"]["id"], b1);
    let ws1 = wait_layout_ev(&mut stream, s1["tree"]["revision"].as_u64().unwrap()).await;
    assert_eq!(ws1["focused_block"], b1);

    // 2. Split right (auto-spawn b2) and down from b2 (auto-spawn b3)
    let s2: Value = http.post(format!("{base}/api/v2/layout/split")).bearer_auth(token)
        .json(&json!({ "block_id": b1, "dir": "right", "ratio": 0.6, "cwd": "/tmp", "name": "pane-b" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let b2 = s2["block_id"].as_str().unwrap().to_string();
    assert_eq!(s2["created_block"]["id"], b2);
    let ws2 = wait_layout_ev(&mut stream, s2["tree"]["revision"].as_u64().unwrap()).await;
    assert_eq!(ws2["root"]["dir"], "row");

    let s3: Value = http.post(format!("{base}/api/v2/layout/split")).bearer_auth(token)
        .json(&json!({ "block_id": b2, "dir": "down", "ratio": 0.5, "cwd": "/tmp", "name": "pane-c" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let b3 = s3["block_id"].as_str().unwrap().to_string();
    let ws3 = wait_layout_ev(&mut stream, s3["tree"]["revision"].as_u64().unwrap()).await;
    assert_eq!(ws3["focused_block"], b3);

    // 3. Directional focus: b3 -> up (b2) -> left (b1) -> next (b2)
    let f1: Value = http.post(format!("{base}/api/v2/layout/focus")).bearer_auth(token)
        .json(&json!({ "target": "up" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(f1["focused_block"], b2);
    let _ = wait_layout_ev(&mut stream, f1["tree"]["revision"].as_u64().unwrap()).await;

    let f2: Value = http.post(format!("{base}/api/v2/layout/focus")).bearer_auth(token)
        .json(&json!({ "target": "left" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(f2["focused_block"], b1);
    let _ = wait_layout_ev(&mut stream, f2["tree"]["revision"].as_u64().unwrap()).await;

    // 4. Zoom toggle on/off
    let z1: Value = http.post(format!("{base}/api/v2/layout/zoom")).bearer_auth(token)
        .json(&json!({ "block_id": b1 }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(z1["zoomed_block"], b1);
    let ws_z1 = wait_layout_ev(&mut stream, z1["tree"]["revision"].as_u64().unwrap()).await;
    assert_eq!(ws_z1["zoomed_block"], b1);

    let z2: Value = http.post(format!("{base}/api/v2/layout/zoom")).bearer_auth(token)
        .json(&json!({ "block_id": b1 }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert!(z2["zoomed_block"].is_null());
    let _ = wait_layout_ev(&mut stream, z2["tree"]["revision"].as_u64().unwrap()).await;

    // 5. Swap b1 <-> b3
    let sw: Value = http.post(format!("{base}/api/v2/layout/swap")).bearer_auth(token)
        .json(&json!({ "block_a": b1, "block_b": b3 }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(sw["tree"]["root"]["a"]["block_id"], b3);
    let _ = wait_layout_ev(&mut stream, sw["tree"]["revision"].as_u64().unwrap()).await;

    // 6. Resize inner col split for b1 to ratio 0.7
    let rz: Value = http.post(format!("{base}/api/v2/layout/resize")).bearer_auth(token)
        .json(&json!({ "block_id": b1, "dir": "col", "ratio": 0.7 }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let col_ratio = rz["tree"]["root"]["b"]["ratio"].as_f64().unwrap();
    assert!((col_ratio - 0.7).abs() < 1e-4, "unexpected col ratio: {col_ratio}");
    let _ = wait_layout_ev(&mut stream, rz["tree"]["revision"].as_u64().unwrap()).await;

    // 7. Move b3 above b2
    let mv: Value = http.post(format!("{base}/api/v2/layout/move")).bearer_auth(token)
        .json(&json!({ "block_id": b3, "target_block_id": b2, "dir": "up" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(mv["tree"]["focused_block"], b3);
    let _ = wait_layout_ev(&mut stream, mv["tree"]["revision"].as_u64().unwrap()).await;

    // 8. Deleting block b3 via /api/v2/blocks/:id collapses it out of layout_tree + broadcasts
    let del_resp = http.delete(format!("{base}/api/v2/blocks/{b3}")).bearer_auth(token)
        .send().await.unwrap();
    assert!(del_resp.status().is_success());
    let after_del: Value = http.get(format!("{base}/api/v2/layout/tree")).bearer_auth(token)
        .send().await.unwrap().json().await.unwrap();
    let ws_del = wait_layout_ev(&mut stream, after_del["tree"]["revision"].as_u64().unwrap()).await;
    assert_ne!(ws_del["focused_block"], b3);

    let _ = state.pty.kill_block(&b1);
    let _ = state.pty.kill_block(&b2);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_layout_tree_restores_and_tracks_wake_and_terminal_exit() {
    let rdir = temp_runtime_dir("layout-restore");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-layout-restore";
    let (addr, state) = spawn_test_daemon("host-layout-restore", token, rdir.clone()).await;
    guard.track(state.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let s1: Value = http.post(format!("{base}/api/v2/layout/split")).bearer_auth(token)
        .json(&json!({ "cwd": "/tmp", "name": "restore-a" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let b1 = s1["block_id"].as_str().unwrap().to_string();
    let s2: Value = http.post(format!("{base}/api/v2/layout/split")).bearer_auth(token)
        .json(&json!({ "block_id": b1, "dir": "right", "cwd": "/tmp", "name": "restore-b" }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let b2 = s2["block_id"].as_str().unwrap().to_string();
    let expected_tree = s2["tree"].clone();

    // Simulate a daemon restart with both live shims still running.
    drop(state);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let pty2 = PtyManager::boot("host-layout-restore".into(), rdir.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener.local_addr().unwrap();
    let state2 = DaemonState::new(
        "host-layout-restore".into(), "host-layout-restore".into(), "test-host".into(),
        "127.0.0.1".into(), addr2.port(), token.into(), None, None, pty2, &rdir,
    );
    let app2 = build_router(state2.clone());
    tokio::spawn(async move { let _ = axum::serve(listener, app2).await; });
    let base2 = format!("http://{addr2}");

    let restored: Value = http.get(format!("{base2}/api/v2/layout/tree")).bearer_auth(token)
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(restored["tree"]["root"], expected_tree["root"]);
    assert_eq!(restored["tree"]["focused_block"], expected_tree["focused_block"]);
    assert_eq!(restored["tree"]["revision"], expected_tree["revision"]);

    // A terminal exit detected by the roster refresh must collapse its leaf.
    let _ = http.delete(format!("{base2}/api/v2/blocks/{b2}")).bearer_auth(token)
        .send().await.unwrap().error_for_status().unwrap();
    let _ = state2.pty.write_input(&b1, bytes::Bytes::from_static(b"exit\r")).unwrap();
    // Shell exit is observed asynchronously; poll the roster refresh until the
    // leaf collapses instead of assuming a fixed delay.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let after_exit: Value = loop {
        let _ = http.get(format!("{base2}/api/v2/roster")).bearer_auth(token)
            .send().await.unwrap().error_for_status().unwrap();
        let tree: Value = http.get(format!("{base2}/api/v2/layout/tree")).bearer_auth(token)
            .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        if tree["tree"]["root"].is_null() || std::time::Instant::now() >= deadline {
            break tree;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(after_exit["tree"]["root"].is_null(), "exited block must leave the layout: {after_exit}");

    // A persisted dormant checkpoint must rejoin the layout when woken.
    // `kill_block` deletes checkpoints by design, so persist a real checkpoint
    // directly to simulate a daemon shutdown with a dormant session.
    let dormant_id = "block:restore-dormant".to_string();
    let dormant_name = "kore-restore-dormant".to_string();
    let dormant_size = PaneSize::clamped(80, 24, 640, 384);
    {
        let store = VtStore::open(&rdir).unwrap();
        let meta = StoredBlockMeta {
            id: dormant_id.clone(),
            name: dormant_name.clone(),
            session_id: "session:restore-dormant".into(),
            cwd: "/tmp".into(),
            command: vec!["/bin/sh".into()],
            provider: "shell".into(),
            custom_title: String::new(),
            title_source: String::new(),
            size: dormant_size,
            checkpoint_seq: 0,
            created_at: 1,
            updated_at: 1,
            resume_token: String::new(),
            resume_records: Vec::new(),
            home_node_id: None,
        };
        let snap = ViewportSnapshot {
            size: dormant_size,
            cursor: Default::default(),
            mode_bits: 0,
            seq: 0,
            scrollback_lines: 0,
            scrollback_base_line: 0,
            scrollback_epoch: 1,
            title: String::new(),
            cwd: "/tmp".into(),
            viewport_ansi: String::new(),
            scrollback_ansi: String::new(),
            restore_ansi: String::new(),
        };
        store.save(&meta, &snap).unwrap();
    }
    drop(state2);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let pty3 = PtyManager::boot("host-layout-restore".into(), rdir.clone()).await.unwrap();
    guard.track(pty3.clone());
    let listener3 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr3 = listener3.local_addr().unwrap();
    let state3 = DaemonState::new(
        "host-layout-restore".into(), "host-layout-restore".into(), "test-host".into(),
        "127.0.0.1".into(), addr3.port(), token.into(), None, None, pty3, &rdir,
    );
    let app3 = build_router(state3.clone());
    tokio::spawn(async move { let _ = axum::serve(listener3, app3).await; });
    let base3 = format!("http://{addr3}");

    let restored_dormant: Value = http.get(format!("{base3}/api/v2/layout/tree")).bearer_auth(token)
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let mut leaves = Vec::new();
    collect_layout_leaf_ids(&restored_dormant["tree"]["root"], &mut leaves);
    assert_eq!(leaves, vec![dormant_id.clone()]);

    let woken: Value = http.post(format!("{base3}/api/v2/blocks/wake")).bearer_auth(token)
        .json(&json!({ "name": dormant_name }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(woken["ok"], true);
    assert_eq!(woken["block"]["status"], "running");

    let _ = state3.pty.kill_block(&b1);
    let _ = state3.pty.kill_block(&dormant_id);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_native_uds_only_http_and_ws_without_tcp() {
    let rdir = temp_runtime_dir("uds-only");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let pty = PtyManager::boot("host-uds-only".into(), rdir.clone()).await.unwrap();
    guard.track(pty.clone());

    // No TcpListener bound at all: UDS must serve HTTP + WS natively.
    let state = DaemonState::new(
        "host-uds-only".into(),
        "host-uds-only".into(),
        "uds-only-host".into(),
        "127.0.0.1".into(),
        0,
        "uds-secret-unused-over-peercred".into(),
        None,
        None,
        pty,
        &rdir,
    );
    let sock_path = rdir.join("daemon.sock");
    let uds_task = spawn_uds_listener(state.clone(), sock_path.clone())
        .await
        .unwrap();

    // Verify socket permissions are strictly 0600 and parent dir is 0700.
    let sock_mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(sock_mode, 0o600, "daemon.sock must be 0600");
    let dir_mode = std::fs::metadata(&rdir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700, "runtime dir must be 0700");

    // 1. Raw HTTP/1.1 request over UDS without Authorization header must succeed via SO_PEERCRED.
    let body = r#"{"name":"uds-only-blk","cols":80,"rows":24,"cwd":"/tmp","command":["/bin/sh"]}"#;
    let req = format!(
        "POST /api/v2/blocks HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let mut stream = UnixStream::connect(&sock_path).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw_resp = Vec::new();
    stream.read_to_end(&mut raw_resp).await.unwrap();
    let resp_text = String::from_utf8_lossy(&raw_resp);
    assert!(
        resp_text.starts_with("HTTP/1.1 200 OK"),
        "expected HTTP 200 over UDS without bearer token, got: {resp_text}"
    );
    let body_str = resp_text.split("\r\n\r\n").nth(1).unwrap_or("");
    let created: Value = serde_json::from_str(body_str).unwrap();
    let block_id = created["block"]["id"].as_str().unwrap().to_string();
    let block_name = created["block"]["name"].as_str().unwrap().to_string();

    // 2. Native WebSocket upgrade over UDS without token query/header.
    let ws_stream = UnixStream::connect(&sock_path).await.unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async("ws://localhost/ws", ws_stream)
        .await
        .unwrap();
    let hello_msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let hello: Value = serde_json::from_str(hello_msg.to_text().unwrap()).unwrap();
    assert_eq!(hello["t"], "hello");

    ws.send(WsMsg::Text(
        json!({
            "t": "sub",
            "id": "uds-sub",
            "sub_id": 1,
            "name": block_name,
            "since_seq": 0,
            "want_scrollback": false
        })
        .to_string(),
    ))
    .await
    .unwrap();

    // Wait for initial snapshot/resume ack, then send command and verify output arrives over UDS WS.
    let mut subscribed = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !subscribed {
        if let Ok(Some(Ok(WsMsg::Binary(bin)))) =
            tokio::time::timeout(Duration::from_millis(500), ws.next()).await
        {
            if let Some((ftype, 1, _, _)) = unpack_frame(&bin) {
                if ftype == FTYPE_TERM_VIEWPORT || ftype == FTYPE_TERM_RESUME_ACK {
                    subscribed = true;
                }
            }
        }
    }
    assert!(subscribed, "expected snapshot/resume_ack over native UDS WS");

    let input_frame = pack_frame(FTYPE_TERM_INPUT, 1, 1, b"echo UDS_NATIVE_OK\r").to_vec();
    ws.send(WsMsg::Binary(input_frame)).await.unwrap();

    let mut seen_output = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !seen_output.contains("UDS_NATIVE_OK") {
        if let Ok(Some(Ok(WsMsg::Binary(bin)))) =
            tokio::time::timeout(Duration::from_millis(500), ws.next()).await
        {
            if let Some((ftype, 1, _, payload)) = unpack_frame(&bin) {
                if ftype == FTYPE_TERM_DATA {
                    seen_output.push_str(&String::from_utf8_lossy(payload));
                }
            }
        }
    }
    assert!(
        seen_output.contains("UDS_NATIVE_OK"),
        "expected UDS_NATIVE_OK over UDS WS, got: {seen_output:?}"
    );

    let _ = state.pty.kill_block(&block_id);
    uds_task.abort();
}

#[tokio::test]
async fn e2e_env_injection_osc7501_server_state_and_osc7577_resume() {
    let rdir = temp_runtime_dir("step2b");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-step2b-test";
    let (addr, state) = spawn_test_daemon("host-step2b", token, rdir.clone()).await;
    let bridge = state.spawn_global_event_bridge();
    guard.track(state.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1a. Daemon MUST reject invalid/reserved env keys with HTTP 400 (including '=' key spoofing).
    for bad_env in [
        json!({ "KORE_BLOCK=block:victim": "" }),
        json!({ "KORE_BLOCK": "spoofed-block" }),
        json!({ "OSC7577_TOKEN": "spoofed-token" }),
    ] {
        let rej = http
            .post(format!("{base}/api/v2/blocks"))
            .bearer_auth(token)
            .json(&json!({ "name": "bad-env-blk", "cwd": "/tmp", "command": ["/bin/sh"], "env": bad_env }))
            .send()
            .await
            .unwrap();
        assert_eq!(rej.status(), reqwest::StatusCode::BAD_REQUEST, "bad env must be rejected with 400");
    }

    // 1b. Spawn block via REST with valid custom env.
    let created: Value = http
        .post(format!("{base}/api/v2/blocks"))
        .bearer_auth(token)
        .json(&json!({
            "name": "step2b-blk",
            "cwd": "/tmp",
            "command": ["/bin/sh"],
            "env": {
                "MY_CUSTOM_ENV": "hello=world"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["ok"], true, "create_block failed: {created}");
    let block_id = created["block"]["id"].as_str().unwrap().to_string();
    let block_name = created["block"]["name"].as_str().unwrap().to_string();

    // 2. Attach a WS client with roster_sub=true AND terminal sub (so receiver_count() > 0).
    let ws_url = format!("ws://{addr}/ws?token={token}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), ws.next()).await;
    ws.send(WsMsg::Text(json!({ "t": "roster_sub" }).to_string()))
        .await
        .unwrap();
    ws.send(WsMsg::Text(
        json!({
            "t": "sub",
            "id": "s2b",
            "sub_id": 1,
            "name": block_name,
            "since_seq": 0,
            "want_scrollback": false
        })
        .to_string(),
    ))
    .await
    .unwrap();

    let mut attached = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !attached {
        if let Ok(Some(Ok(WsMsg::Binary(bin)))) =
            tokio::time::timeout(Duration::from_millis(300), ws.next()).await
        {
            if let Some((ftype, 1, _, _)) = unpack_frame(&bin) {
                if ftype == FTYPE_TERM_VIEWPORT || ftype == FTYPE_TERM_RESUME_ACK {
                    attached = true;
                }
            }
        }
    }
    assert!(attached, "WS client should be attached to block");

    // 3. Verify TERM_PROGRAM, TERM_PROGRAM_VERSION, custom env, and anti-spoof KORE_BLOCK / OSC7577_TOKEN.
    state
        .pty
        .write_input(
            &block_id,
            bytes::Bytes::from_static(
                b"printf '%s:%s|%s|%s|%s|%s:%s\\n' ENV_CHECK \"$TERM_PROGRAM\" \"$TERM_PROGRAM_VERSION\" \"$MY_CUSTOM_ENV\" \"$KORE_BLOCK\" \"$OSC7577_TOKEN\" END_ENV\r",
            ),
        )
        .unwrap();

    let mut env_line = String::new();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        let cap = state.pty.capture(&block_id, 50, false, false).unwrap_or_default();
        if let Some(start) = cap.find("ENV_CHECK:") {
            if let Some(end) = cap[start..].find(":END_ENV") {
                env_line = cap[start + "ENV_CHECK:".len()..start + end].to_string();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let parts: Vec<&str> = env_line.split('|').collect();
    assert_eq!(parts.len(), 5, "expected 5 env fields, got {env_line:?}");
    assert_eq!(parts[0], "kore");
    assert_eq!(parts[1], kore_proto::APP_VERSION);
    assert_eq!(parts[2], "hello=world");
    assert_eq!(parts[3], block_id, "user --env must not spoof KORE_BLOCK");
    let osc7577_token = parts[4].to_string();
    assert_eq!(osc7577_token.len(), 32, "OSC7577_TOKEN must be 32 hex chars, got {osc7577_token:?}");
    assert_ne!(osc7577_token, "spoofed-token", "user --env must not spoof OSC7577_TOKEN");
    assert!(osc7577_token.chars().all(|c| c.is_ascii_hexdigit()));

    // 4. OSC 7501 capability query MUST get daemon reply even while WS client is attached.
    state
        .pty
        .write_input(
            &block_id,
            bytes::Bytes::from_static(
                b"stty -echo -icanon min 0 time 15; printf '\\033]7501;?\\033\\\\'; reply=$(dd bs=128 count=1 2>/dev/null | tr '\\033' 'E'); stty echo icanon; printf '\\n%s:%s:%s\\n' Q7501 \"$reply\" ENDQ\r",
            ),
        )
        .unwrap();
    let mut query_reply = String::new();
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        let cap = state.pty.capture(&block_id, 50, false, false).unwrap_or_default();
        if let Some(start) = cap.find("Q7501:") {
            if let Some(end) = cap[start..].find(":ENDQ") {
                query_reply = cap[start + "Q7501:".len()..start + end].to_string();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(
        query_reply.contains("7501;?:states=") && query_reply.contains("kinds=permission,question,auth"),
        "expected authoritative OSC 7501 reply while WS attached, got: {query_reply:?}"
    );

    // 5. OSC 7501 working -> blocked -> server-held program-status + /api/v2/activity + WS broadcast.
    // Per OSC 7501 spec, `title=` and `msg=` values are base64-encoded (`SW5kZXhpbmc=` = "Indexing").
    state
        .pty
        .write_input(
            &block_id,
            bytes::Bytes::from_static(
                b"printf '\\033]7501;id=job1:state=working:progress=42:app=claude:title=SW5kZXhpbmc=\\033\\\\'\r",
            ),
        )
        .unwrap();

    let mut saw_working = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let resp: Value = http
            .get(format!("{base}/api/v2/blocks/{block_id}/program-status"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if resp["program_status"]["activity"].as_str() == Some("working") {
            saw_working = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(saw_working, "expected server-held program_status activity=working");

    // Emit OSC 133;A (PromptStart) and verify `working` is cleared automatically!
    state
        .pty
        .write_input(
            &block_id,
            bytes::Bytes::from_static(b"printf '\\033]133;A\\033\\\\'\r"),
        )
        .unwrap();
    let mut cleared_on_prompt = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let resp: Value = http
            .get(format!("{base}/api/v2/blocks/{block_id}/program-status"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if resp["program_status"]["activity"].as_str() == Some("idle") {
            cleared_on_prompt = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(cleared_on_prompt, "expected OSC 133 PromptStart to clear OSC 7501 working state");

    // Now emit `blocked` (`QXBwcm92ZQ==` = "Approve") and verify REST /api/v2/activity + WS `activity` broadcast.
    state
        .pty
        .write_input(
            &block_id,
            bytes::Bytes::from_static(
                b"printf '\\033]7501;id=ask1:state=blocked:kind=permission:app=claude:title=QXBwcm92ZQ==\\033\\\\'\r",
            ),
        )
        .unwrap();
    let mut saw_ws_blocked = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !saw_ws_blocked {
        if let Ok(Some(Ok(WsMsg::Text(txt)))) =
            tokio::time::timeout(Duration::from_millis(250), ws.next()).await
        {
            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                if v["t"] == "activity"
                    && v["records"].as_array().is_some_and(|arr| {
                        arr.iter().any(|r| r["state"] == "blocked" && r["app"] == "claude")
                    })
                {
                    saw_ws_blocked = true;
                }
            }
        }
    }
    assert!(saw_ws_blocked, "expected WS BroadcastEvent::Activity with blocked record");

    let act_resp: Value = http
        .get(format!("{base}/api/v2/activity"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        act_resp["records"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|r| r["state"] == "blocked" && r["title"] == "Approve")),
        "expected blocked activity in GET /api/v2/activity, got: {act_resp}"
    );

    // 6. OSC 7577: forged MAC is untrusted, arbitrary `/bin/sh` is untrusted (no_rule),
    //    while HMAC-SHA256 signed + timely + allowlisted `claude --resume` is trusted & chosen.
    use base64::Engine as _;
    let now_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let bad_rule_prefix = format!(
        "id=sh-cmd:app=sh:time={now_ts}:cmd=WyIvYmluL3NoIiwiLWMiLCJlY2hvIHJlc3VtZWQiXQ==:cwd=/tmp"
    );
    let bad_rule_mac =
        kore_pty::osc7577::hmac_sha256_hex(osc7577_token.as_bytes(), bad_rule_prefix.as_bytes());
    let good_cmd_b64 = base64::engine::general_purpose::STANDARD
        .encode(r#"["claude","--resume","11111111-2222-3333-4444-555555555555"]"#);
    let signed_prefix =
        format!("id=agent-1:app=claude:time={now_ts}:cmd={good_cmd_b64}:cwd=/tmp");
    let mac = kore_pty::osc7577::hmac_sha256_hex(osc7577_token.as_bytes(), signed_prefix.as_bytes());
    let osc7577_cmd = format!(
        "printf '\\033]7577;id=forged:app=evil:time={now_ts}:cmd=L2Jpbi9zaA==:mac=deadbeef\\033\\\\\\033]7577;{bad_rule_prefix}:mac={bad_rule_mac}\\033\\\\\\033]7577;{signed_prefix}:mac={mac}\\033\\\\'\r"
    );
    state
        .pty
        .write_input(&block_id, bytes::Bytes::from(osc7577_cmd))
        .unwrap();

    let mut resume_records: Vec<Value> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let resp: Value = http
            .get(format!("{base}/api/v2/blocks/{block_id}/program-resume"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(arr) = resp["records"].as_array() {
            if arr.len() >= 3 {
                resume_records = arr.clone();
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    // Rex GET /program-resume returns records newest-first, omits `trusted` when false,
    // and enforces strict `additionalProperties: false` schema (no `id`/`app`/`title`).
    let allowed_keys = [
        "chosen",
        "command",
        "cwd",
        "env",
        "owner",
        "program",
        "reported_at",
        "reported_command",
        "rule",
        "source",
        "trusted",
        "untrusted_reason",
    ];
    for rec in &resume_records {
        let obj = rec.as_object().expect("program resume record must be JSON object");
        for k in obj.keys() {
            assert!(
                allowed_keys.contains(&k.as_str()),
                "unexpected non-Rex property {k:?} in program_resume_records: {rec}"
            );
        }
    }
    assert_eq!(resume_records[0]["program"], "claude");
    let forged = resume_records
        .iter()
        .find(|r| r["untrusted_reason"] == "invalid_mac")
        .expect("forged OSC 7577 record should be tracked as untrusted");
    assert!(forged.get("trusted").is_none());
    assert_eq!(forged["untrusted_reason"], "invalid_mac");
    let sh_rec = resume_records
        .iter()
        .find(|r| r["program"] == "sh")
        .expect("non-allowlisted command should be recorded as untrusted");
    assert!(sh_rec.get("trusted").is_none());
    assert_eq!(sh_rec["untrusted_reason"], "missing_pid");
    assert_eq!(sh_rec["program"], "sh");
    // Signed allowlisted command emitted without mandatory `pid=` MUST be rejected as missing_pid.
    let no_pid_rec = resume_records
        .iter()
        .find(|r| r["program"] == "claude")
        .expect("signed OSC 7577 record without pid= should still be recorded");
    assert!(no_pid_rec.get("trusted").is_none());
    assert_eq!(no_pid_rec["untrusted_reason"], "missing_pid");
    assert_eq!(no_pid_rec["program"], "claude");
    assert_eq!(
        no_pid_rec["command"],
        json!(["claude", "--resume", "11111111-2222-3333-4444-555555555555"])
    );

    let _ = state.pty.kill_block(&block_id);
    bridge.abort();
}

#[tokio::test]
async fn e2e_osc7577_persists_across_restart_and_wakes_and_strips_daemon_secrets() {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt;

    let tmp_root = std::env::temp_dir().join(format!(
        "kore-e2e-7577-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&tmp_root).unwrap();
    let mut guard = common::TestRuntimeGuard::new(tmp_root.clone());
    let rdir = tmp_root.join("run");
    // Create a fake `claude` script (`#!/usr/bin/env python3`) so `/proc/<pid>/cmdline`
    // is `["python3", "<tmp>/bin/claude", ...]`, matching the `claude` trust rule's
    // real-cmdline verification. When invoked with `--resume`, it records its args to
    // `marker_file`; otherwise it prints `CLAUDE_READY:<pid>|<token>:END` and reads
    // commands/OSC sequences from stdin (or sleeps until stdin closes).
    let fake_bin = tmp_root.join("bin");
    std::fs::create_dir_all(&fake_bin).unwrap();
    let marker_file = tmp_root.join("wake_marker.txt");
    let claude_script = fake_bin.join("claude");
    std::fs::write(
        &claude_script,
        format!(
            "#!/usr/bin/env python3\nimport os, sys, time\nif '--resume' in sys.argv:\n    open({:?}, 'w').write('RESUMED_ARGS:' + ' '.join(sys.argv[1:]) + '\\n')\n    time.sleep(5)\n    sys.exit(0)\nprint(f'PCHK:{{os.getpid()}}|{{os.environ.get(\"OSC7577_TOKEN\", \"\")}}|{{os.environ.get(\"KORE_TOKEN\", \"NONE\")}}|{{os.environ.get(\"KORE_RELAY_TOKEN\", \"NONE\")}}:END', flush=True)\nfor line in sys.stdin:\n    line = line.strip()\n    if line == 'EXIT':\n        sys.exit(0)\n    if line.startswith('OSC:'):\n        sys.stdout.write('\\x1b]7577;' + line[4:] + '\\x1b\\\\')\n        sys.stdout.flush()\n",
            marker_file.to_string_lossy().to_string()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&claude_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Boot first PtyManager, spawn fake `claude` directly inside the block.
    let mgr1 = kore_pty::PtyManager::boot("restart-host".into(), rdir.clone())
        .await
        .unwrap();
    let blk = mgr1
        .create_block(kore_pty::CreateBlockOpts {
            name: Some("kore-persist".into()),
            cwd: Some(tmp_root.to_string_lossy().to_string()),
            command: Some(vec![
                claude_script.to_string_lossy().to_string(),
                "--model".into(),
                "opus".into(),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();
    let block_id = blk.id.clone();

    // Read child PID + OSC7577_TOKEN and verify KORE_TOKEN / KORE_RELAY_TOKEN are absent.
    let mut tok = String::new();
    let mut claude_pid: u32 = 0;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let cap = mgr1.capture(&block_id, 40, false, false).unwrap_or_default();
        if let Some(s) = cap.find("PCHK:") {
            if let Some(e) = cap[s..].find(":END") {
                let inner = &cap[s + 5..s + e];
                let parts: Vec<&str> = inner.split('|').collect();
                if parts.len() == 4 && parts[1].len() == 32 {
                    claude_pid = parts[0].parse::<u32>().unwrap_or(0);
                    assert_eq!(parts[2], "NONE", "KORE_TOKEN must not leak to PTY child");
                    assert_eq!(parts[3], "NONE", "KORE_RELAY_TOKEN must not leak to PTY child");
                    tok = parts[1].to_string();
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert_eq!(tok.len(), 32, "expected 32-char OSC7577_TOKEN");
    assert!(claude_pid > 0, "expected live claude child PID");

    // Emit first signed record with mandatory pid= before restart
    let now_ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let cmd1_b64 = base64::engine::general_purpose::STANDARD.encode(
        serde_json::to_string(&vec![
            claude_script.to_string_lossy().to_string(),
            "--resume".into(),
            "sess-before-restart".into(),
        ])
        .unwrap(),
    );
    let prefix1 = format!(
        "id=r1:app=claude:time={now_ts}:pid={claude_pid}:cmd={cmd1_b64}:cwd={}",
        tmp_root.display()
    );
    let mac1 = kore_pty::osc7577::hmac_sha256_hex(tok.as_bytes(), prefix1.as_bytes());
    mgr1.write_input(
        &block_id,
        bytes::Bytes::from(format!("OSC:{prefix1}:mac={mac1}\n")),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_r1 = false;
    while Instant::now() < deadline {
        if let Some(recs) = mgr1.program_resume_records(&block_id) {
            if recs.iter().any(|r| r.id == "r1" && r.trusted) {
                saw_r1 = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(saw_r1, "r1 must be trusted before restart");
    mgr1.flush_checkpoints();
    drop(mgr1);

    // 2. Boot a fresh PtyManager on the same runtime_dir (simulates daemon SIGINT restart).
    let mgr2 = kore_pty::PtyManager::boot("restart-host".into(), rdir.clone())
        .await
        .unwrap();
    guard.track(mgr2.clone());
    let recs_after = mgr2
        .program_resume_records(&block_id)
        .expect("block should recover after restart");
    assert!(
        recs_after.iter().any(|r| r.id == "r1" && r.trusted),
        "r1 must survive daemon restart: {recs_after:?}"
    );

    // Emit a second signed record with mandatory pid= and original OSC7577_TOKEN — must STILL be trusted!
    let now_ts2 = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let cmd2_b64 = base64::engine::general_purpose::STANDARD.encode(
        serde_json::to_string(&vec![
            claude_script.to_string_lossy().to_string(),
            "--resume".into(),
            "sess-after-restart".into(),
        ])
        .unwrap(),
    );
    let prefix2 = format!(
        "id=r2:app=claude:time={now_ts2}:pid={claude_pid}:cmd={cmd2_b64}:cwd={}",
        tmp_root.display()
    );
    let mac2 = kore_pty::osc7577::hmac_sha256_hex(tok.as_bytes(), prefix2.as_bytes());
    mgr2.write_input(
        &block_id,
        bytes::Bytes::from(format!("OSC:{prefix2}:mac={mac2}\n")),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_r2 = false;
    while Instant::now() < deadline {
        if let Some(recs) = mgr2.program_resume_records(&block_id) {
            if recs.iter().any(|r| r.id == "r2" && r.trusted && r.chosen) {
                saw_r2 = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(saw_r2, "r2 emitted after daemon restart must be trusted and chosen");

    // Exit the fake claude process so the block becomes Exited, then wake_block and verify it runs r2!
    mgr2.write_input(&block_id, bytes::Bytes::from_static(b"EXIT\n")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if mgr2.get_block(&block_id).map(|b| b.status) == Some(kore_proto::model::BlockStatus::Exited) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert_eq!(
        mgr2.get_block(&block_id).map(|b| b.status),
        Some(kore_proto::model::BlockStatus::Exited)
    );

    mgr2.wake_block(&block_id).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !marker_file.exists() {
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(marker_file.exists(), "wake_block must execute chosen trusted resume command");
    let marker = std::fs::read_to_string(&marker_file).unwrap();
    assert!(
        marker.contains("RESUMED_ARGS:--resume sess-after-restart --model opus"),
        "expected r2 rebuilt resume args (carrying --model opus from real launch cmdline), got {marker:?}"
    );
    let _ = mgr2.kill_block(&block_id);
}

#[tokio::test]
async fn e2e_ambiguous_target_swap_same_and_single_instance_uds_lock() {
    let rdir = std::env::temp_dir().join(format!(
        "kore-e2e-amb-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "test-amb-token";
    let (addr, state) = spawn_test_daemon("host-amb", token, rdir.clone()).await;
    guard.track(state.pty.clone());
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Spawn a real UDS listener and verify a second listener on the same runtime_dir is rejected.
    let sock_path = rdir.join("daemon.sock");
    let uds1 = kore_daemon::uds::spawn_uds_listener(state.clone(), sock_path.clone())
        .await
        .expect("first UDS listener should succeed");
    let uds2 = kore_daemon::uds::spawn_uds_listener(state.clone(), sock_path.clone()).await;
    assert!(
        uds2.is_err(),
        "second daemon binding the same runtime_dir must be rejected by flock"
    );
    uds1.abort();

    // 2. Create two blocks with identical label `kore-dup` and verify ambiguity returns 409 code=ambiguous.
    let mut ids = Vec::new();
    for _ in 0..2 {
        let resp: Value = http
            .post(format!("{base}/api/v2/blocks"))
            .bearer_auth(token)
            .json(&json!({ "name": "kore-dup", "command": ["/bin/sh", "-c", "sleep 30"] }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        ids.push(resp["block"]["id"].as_str().unwrap().to_string());
    }

    let get_resp = http
        .get(format!("{base}/api/v2/blocks/dup"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), reqwest::StatusCode::CONFLICT);
    let get_body: Value = get_resp.json().await.unwrap();
    assert_eq!(get_body["code"], "ambiguous");
    assert_eq!(get_body["candidates"].as_array().unwrap().len(), 2);

    let kill_resp = http
        .post(format!("{base}/api/v2/blocks/kill"))
        .bearer_auth(token)
        .json(&json!({ "name": "dup" }))
        .send()
        .await
        .unwrap();
    assert_eq!(kill_resp.status(), reqwest::StatusCode::CONFLICT);
    // Both blocks must STILL exist!
    assert!(state.pty.get_block(&ids[0]).is_some());
    assert!(state.pty.get_block(&ids[1]).is_some());

    // 3. `swap A A` must return HTTP 400 (not 200 silent no-op).
    let swap_resp = http
        .post(format!("{base}/api/v2/layout/swap"))
        .bearer_auth(token)
        .json(&json!({ "block_a": ids[0], "block_b": ids[0] }))
        .send()
        .await
        .unwrap();
    assert_eq!(swap_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // 4. Layout focus/zoom/swap on missing targets return 404 code=not_found, and ambiguous return 409 code=ambiguous.
    for (path, body) in [
        ("/api/v2/layout/focus", json!({ "target": "nonexistent-xyz" })),
        ("/api/v2/layout/zoom", json!({ "block_id": "nonexistent-xyz" })),
        ("/api/v2/layout/swap", json!({ "block_a": "nonexistent-xyz", "block_b": ids[0] })),
    ] {
        let r = http.post(format!("{base}{path}")).bearer_auth(token).json(&body).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::NOT_FOUND, "{path} missing target must be 404");
        let j: Value = r.json().await.unwrap();
        assert_eq!(j["code"], "not_found", "{path} missing target must carry code=not_found");
    }
    for (path, body) in [
        ("/api/v2/layout/focus", json!({ "target": "dup" })),
        ("/api/v2/layout/zoom", json!({ "block_id": "dup" })),
        ("/api/v2/layout/swap", json!({ "block_a": "dup", "block_b": ids[0] })),
    ] {
        let r = http.post(format!("{base}{path}")).bearer_auth(token).json(&body).send().await.unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::CONFLICT, "{path} ambiguous target must be 409");
        let j: Value = r.json().await.unwrap();
        assert_eq!(j["code"], "ambiguous", "{path} ambiguous target must carry code=ambiguous");
    }

    // 5. Second `kore_daemon::serve` on the same runtime_dir must fail on daemon.lock BEFORE
    //    touching shims, leaving daemon A's live blocks running.
    let uds_hold = kore_daemon::uds::spawn_uds_listener(state.clone(), sock_path.clone())
        .await
        .expect("re-bind UDS for serve lock test");
    let dup_serve = kore_daemon::serve(kore_daemon::DaemonConfig {
        bind: None,
        token: token.into(),
        host_id: "host-dup-2".into(),
        label: "dup2".into(),
        runtime_dir: rdir.clone(),
        join_url: None,
        peers: Vec::new(),
        relay_url: None,
        relay_token: None,
    })
    .await;
    assert!(dup_serve.is_err(), "second serve() on same runtime_dir must fail on flock");
    tokio::time::sleep(Duration::from_millis(200)).await;
    for id in &ids {
        let blk = state.pty.get_block(id).expect("block must still exist");
        assert_eq!(blk.status, kore_proto::model::BlockStatus::Running, "block {id} must remain running");
    }
    uds_hold.abort();

    for id in ids {
        let _ = state.pty.kill_block(&id);
    }
}
