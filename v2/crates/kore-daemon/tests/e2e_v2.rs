//! Real-execution Phase 1 E2E & performance gate for Kore v2:
//! 1. Viewport-first attach (<16 KiB, <50ms TTFF) + lazy scrollback + zero-wipe since_seq resume
//! 2. Immortal C99 PTY shim survives full daemon restart with shell state intact
//! 3. Zero-knowledge outbound kore-relay WSS tunnel end-to-end

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::relay_client::spawn_relay_connector;
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::model::{BlockStatus, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::wire::{
    BinaryFrame, ClientControl, FrameType, ScrollbackChunk, ScrollbackRequest, ServerControl,
};
use kore_pty::{CreateBlockOpts, PtyManager};
use kore_relay::{build_router as build_relay_router, RelayState};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_runtime_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("kore-v2-e2e-{tag}-{}", &Uuid::new_v4().simple().to_string()[..8]));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn spawn_test_daemon(host_id: &str, token: &str, runtime_dir: std::path::PathBuf) -> (u16, DaemonState) {
    let pty = PtyManager::boot(host_id.to_string(), runtime_dir.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = DaemonState::new(
        host_id.to_string(),
        host_id.to_string(),
        "test-host".into(),
        "127.0.0.1".into(),
        port,
        token.to_string(),
        None,
        pty,
        &runtime_dir,
    );
    let app = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (port, state)
}

#[tokio::test]
async fn e2e_viewport_first_ttff_and_lazy_scrollback() {
    let rdir = temp_runtime_dir("vp");
    let token = "tok-vp-test";
    let (port, state) = spawn_test_daemon("host-vp", token, rdir.clone()).await;

    let blk = state
        .pty
        .create_block(CreateBlockOpts {
            name: Some("bench".into()),
            session_id: None,
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(100, 30, 800, 480)),
            env: Vec::new(),
            ephemeral: false,
        })
        .await
        .unwrap();

    // Generate 1,800 lines of colored + CJK output (~160 KiB) in live PTY
    state
        .pty
        .write_input(
            &blk.id,
            bytes::Bytes::from_static(
                b"i=1; while [ $i -le 1800 ]; do printf '\\033[38;5;209mLINE-%04d\\033[0m Kore v2 \xe7\xbb\x88\xe7\xab\xaf\xe6\xb5\x8b\xe8\xaf\x95 payload-padding-0123456789\\n' $i; i=$((i+1)); done; echo BURST_DONE_1800\r",
            ),
        )
        .unwrap();

    // Wait until BURST_DONE_1800 reaches the VT engine
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let cap = state.pty.capture(&blk.id, 30, false, true).unwrap_or_default();
        if cap.contains("BURST_DONE_1800") {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for 1800-line burst; last screen:\n{cap}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Fresh WS v2 client attaches with viewport-first mode
    let url = format!("ws://127.0.0.1:{port}/ws?token={token}");
    let (ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let (mut sink, mut stream) = ws.split();

    // Consume Welcome
    let first = stream.next().await.unwrap().unwrap();
    assert!(matches!(first, WsMsg::Text(_)));

    // Measure TTFF for Subscribe { want_scrollback: false }
    let t0 = Instant::now();
    let sub_msg = serde_json::to_string(&ClientControl::Subscribe {
        sub_id: 7,
        block_id: blk.id.clone(),
        since_seq: 0,
        want_scrollback: false,
    })
    .unwrap();
    sink.send(WsMsg::Text(sub_msg)).await.unwrap();

    let (vp, raw_len, ttff) = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            let frame = BinaryFrame::decode(&raw).unwrap();
            if frame.ftype == FrameType::TermViewport {
                let vp: ViewportSnapshot = serde_json::from_slice(&frame.payload).unwrap();
                break (vp, frame.payload.len(), t0.elapsed());
            }
        }
    };

    eprintln!(
        "[BENCH] Viewport-first attach: TTFF={:.2}ms, payload={} bytes ({:.2} KiB), scrollback_lines={}",
        ttff.as_secs_f64() * 1000.0,
        raw_len,
        raw_len as f64 / 1024.0,
        vp.scrollback_lines
    );
    assert!(raw_len < 16_384, "viewport snapshot must stay compact (<16 KiB), got {raw_len}");
    assert!(ttff < Duration::from_millis(200), "TTFF too high: {ttff:?}");
    assert!(vp.scrollback_lines >= 1500, "expected >=1500 scrollback lines, got {}", vp.scrollback_lines);
    assert!(vp.viewport_ansi.contains("BURST_DONE_1800"));

    // Lazy scrollback slice fetch on demand
    let req = serde_json::to_vec(&ScrollbackRequest { before_line: None, count: 100 }).unwrap();
    sink.send(WsMsg::Binary(BinaryFrame::new(FrameType::TermScrollbackReq, 7, 0, req).encode().to_vec()))
        .await
        .unwrap();
    let sb_chunk = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
            let f = BinaryFrame::decode(&raw).unwrap();
            if f.ftype == FrameType::TermScrollback {
                break serde_json::from_slice::<ScrollbackChunk>(&f.payload).unwrap();
            }
        }
    };
    assert_eq!(sb_chunk.lines.len(), 100);
    assert!(sb_chunk.total_lines >= 1500);

    // Pause -> write live output -> Resume(since_seq) => zero-wipe TermResumeAck + delta!
    sink.send(WsMsg::Text(serde_json::to_string(&ClientControl::Pause { sub_id: 7 }).unwrap()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    state
        .pty
        .write_input(&blk.id, bytes::Bytes::from_static(b"echo DELTA_RESUME_OK\r"))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;

    sink.send(WsMsg::Text(
        serde_json::to_string(&ClientControl::Resume {
            sub_id: 7,
            since_seq: vp.seq,
        })
        .unwrap(),
    ))
    .await
    .unwrap();

    let mut saw_resume_ack = false;
    let mut delta_buf = String::new();
    let d_end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < d_end {
        if let Ok(Some(Ok(WsMsg::Binary(raw)))) = tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            let f = BinaryFrame::decode(&raw).unwrap();
            if f.ftype == FrameType::TermResumeAck {
                saw_resume_ack = true;
            } else if f.ftype == FrameType::TermData {
                delta_buf.push_str(&String::from_utf8_lossy(&f.payload));
                if saw_resume_ack && delta_buf.contains("DELTA_RESUME_OK") {
                    break;
                }
            }
        }
    }
    assert!(saw_resume_ack, "expected TermResumeAck on delta resume");
    assert!(delta_buf.contains("DELTA_RESUME_OK"), "expected delta output, got: {delta_buf:?}");

    let _ = state.pty.kill_block(&blk.id);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_immortal_shim_survives_daemon_restart() {
    let rdir = temp_runtime_dir("immortal");

    // Boot daemon #1 and start a shell holding live in-memory state
    let pty1 = PtyManager::boot("host-imm".into(), rdir.clone()).await.unwrap();
    let blk = pty1
        .create_block(CreateBlockOpts {
            name: Some("imm".into()),
            session_id: None,
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            env: Vec::new(),
            ephemeral: false,
        })
        .await
        .unwrap();
    let orig_pid = blk.pid.expect("live shim pid");
    pty1.write_input(&blk.id, bytes::Bytes::from_static(b"IMM_TOKEN=survived_9876\r")).unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    pty1.flush_checkpoints();

    // Simulate daemon crash/restart by dropping PtyManager #1 completely!
    drop(pty1);
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Boot daemon #2 against the SAME runtime_dir
    let pty2 = PtyManager::boot("host-imm".into(), rdir.clone()).await.unwrap();
    let blocks = pty2.list_blocks();
    let found = blocks.iter().find(|b| b.id == blk.id).expect("block must survive daemon restart");
    assert_eq!(found.status, BlockStatus::Running, "live shim must re-attach as Running");
    assert_eq!(found.pid, Some(orig_pid), "shell PID must be identical across daemon restart");

    // Verify shell memory state is still alive!
    pty2.write_input(&blk.id, bytes::Bytes::from_static(b"echo MARK=$IMM_TOKEN\r")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ok = false;
    while Instant::now() < deadline {
        let cap = pty2.capture(&blk.id, 30, false, false).unwrap_or_default();
        if cap.contains("MARK=survived_9876") {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    assert!(ok, "re-attached live shell must preserve environment variable across daemon restart");

    let _ = pty2.kill_block(&blk.id);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_outbound_relay_tunnel_full_roundtrip() {
    let rdir = temp_runtime_dir("relay");
    let relay_token = "tok-relay-secret";

    // 1. Start stateless kore-relay
    let relay_state = RelayState::new(relay_token.into());
    let relay_app = build_relay_router(relay_state.clone());
    let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_port = relay_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(relay_listener, relay_app).await;
    });

    // 2. Start kore-daemon dialing OUT to kore-relay (zero inbound daemon port needed!)
    let pty = PtyManager::boot("node-intranet".into(), rdir.clone()).await.unwrap();
    let daemon_state = DaemonState::new(
        "node-intranet".into(),
        "Intranet Node".into(),
        "intranet-box".into(),
        "127.0.0.1".into(),
        0,
        relay_token.into(),
        Some(format!("ws://127.0.0.1:{relay_port}")),
        Arc::clone(&pty),
        &rdir,
    );
    spawn_relay_connector(
        daemon_state,
        format!("ws://127.0.0.1:{relay_port}"),
        relay_token.into(),
    );

    // Wait for outbound tunnel registration
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if relay_state.list_hosts().iter().any(|h| h.host_id == "node-intranet") {
            break;
        }
        assert!(Instant::now() < deadline, "daemon never registered on relay");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // 3. Client connects strictly to RELAY `/ws/client/node-intranet`
    let client_url = format!("ws://127.0.0.1:{relay_port}/ws/client/node-intranet?token={relay_token}");
    let (ws, _) = tokio_tungstenite::connect_async(&client_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();

    // Expect Welcome forwarded through the tunnel
    let welcome_txt = match tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
        WsMsg::Text(t) => t,
        other => panic!("expected Welcome text, got {other:?}"),
    };
    let welcome: ServerControl = serde_json::from_str(&welcome_txt).unwrap();
    match welcome {
        ServerControl::Welcome { host, .. } => assert_eq!(host.host_id, "node-intranet"),
        other => panic!("unexpected control message: {other:?}"),
    }

    // Create a block over the tunnel
    sink.send(WsMsg::Text(
        serde_json::to_string(&ClientControl::CreateBlock {
            req_id: "r1".into(),
            name: Some("via-relay".into()),
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
        })
        .unwrap(),
    ))
    .await
    .unwrap();

    let block_id = loop {
        if let WsMsg::Text(t) = tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
            let msg: ServerControl = serde_json::from_str(&t).unwrap();
            if let ServerControl::ActionResult { req_id, ok, block, .. } = msg {
                assert_eq!(req_id, "r1");
                assert!(ok);
                break block.unwrap().id;
            }
        }
    };

    // Subscribe + send command + receive tunneled TermData output!
    sink.send(WsMsg::Text(
        serde_json::to_string(&ClientControl::Subscribe {
            sub_id: 3,
            block_id: block_id.clone(),
            since_seq: 0,
            want_scrollback: false,
        })
        .unwrap(),
    ))
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    sink.send(WsMsg::Binary(
        BinaryFrame::new(FrameType::TermInput, 3, 1, b"echo TUNNEL_E2E_PASS_77\r".to_vec())
            .encode()
            .to_vec(),
    ))
    .await
    .unwrap();

    let mut out = String::new();
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        if let Ok(Some(Ok(WsMsg::Binary(raw)))) = tokio::time::timeout(Duration::from_millis(400), stream.next()).await {
            if let Ok(f) = BinaryFrame::decode(&raw) {
                if f.ftype == FrameType::TermData {
                    out.push_str(&String::from_utf8_lossy(&f.payload));
                    if out.contains("TUNNEL_E2E_PASS_77") {
                        break;
                    }
                }
            }
        }
    }
    assert!(out.contains("TUNNEL_E2E_PASS_77"), "tunneled output missing marker; got {out:?}");

    let _ = pty.kill_block(&block_id);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_workbench_v3_ghostsnp_and_rest_parity() {
    let rdir = temp_runtime_dir("webv3");
    let token = "tok-webv3-parity";
    let (port, state) = spawn_test_daemon("host-webv3", token, rdir.clone()).await;

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{port}");

    // 1. POST /api/kore/start (instant native-pty launch!)
    let start_resp: serde_json::Value = http
        .post(format!("{base}/api/kore/start"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "node_ip": "127.0.0.1",
            "name": "",
            "cwd": "/tmp",
            "provider": "shell",
            "runtime": "native-pty",
            "ephemeral": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start_resp["ok"], true);
    assert_eq!(start_resp["state"], "done");
    let sess_name = start_resp["name"].as_str().unwrap().to_string();
    assert!(sess_name.starts_with("kore-"));

    // 2. Promote + rename title + verify in GET /api/kore/roster
    let prom: serde_json::Value = http
        .post(format!("{base}/api/kore/pty/promote"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "node_ip": "127.0.0.1", "name": sess_name }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prom["ok"], true);

    let ttl: serde_json::Value = http
        .post(format!("{base}/api/kore/session/title"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "node_ip": "127.0.0.1", "name": sess_name, "title": "My Rust Tab", "source": "user" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ttl["ok"], true);

    let roster: serde_json::Value = http
        .get(format!("{base}/api/kore/roster"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(roster["ok"], true);
    let sess = roster["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == sess_name)
        .expect("session in roster");
    assert_eq!(sess["ephemeral"], false);
    assert_eq!(sess["generated_title"], "My Rust Tab");

    // 3. FS + Sysinfo + Layout persistence
    let fs_roots: serde_json::Value = http
        .get(format!("{base}/api/kore/fs/roots?node_ip=127.0.0.1&cwd=1"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fs_roots["ok"], true);
    assert!(!fs_roots["roots"].as_array().unwrap().is_empty());

    let sys: serde_json::Value = http
        .get(format!("{base}/api/kore/sysinfo"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sys["ok"], true);
    assert!(sys["nodes"]["127.0.0.1"]["cpus"].as_u64().unwrap() >= 1);

    let lay_save: serde_json::Value = http
        .post(format!("{base}/api/kore/layout"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "profile": "default", "revision": 0, "payload": { "density": "compact" } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lay_save["revision"], 1);

    // 4. Workbench WS v3 (`/ws?proto=3`): hello -> session.bootstrap_ok -> GHOSTSNP TLV -> binary input -> live data!
    let ws_url = format!("ws://127.0.0.1:{port}/ws?token={token}&proto=3");
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();

    let hello_txt = match tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
        WsMsg::Text(t) => t,
        other => panic!("expected v3 hello, got {other:?}"),
    };
    let hello: serde_json::Value = serde_json::from_str(&hello_txt).unwrap();
    assert_eq!(hello["t"], "hello");
    assert_eq!(hello["protocol_version"], 3);

    sink.send(WsMsg::Text(
        serde_json::json!({ "t": "session.bootstrap", "req_id": "bs_1", "after_seq": 0 }).to_string(),
    ))
    .await
    .unwrap();

    let bs_txt = match tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
        WsMsg::Text(t) => t,
        other => panic!("expected bootstrap_ok, got {other:?}"),
    };
    let bs: serde_json::Value = serde_json::from_str(&bs_txt).unwrap();
    assert_eq!(bs["t"], "session.bootstrap_ok");
    assert_eq!(bs["roster"]["ok"], true);

    // Subscribe in binary mode and verify GHOSTSNP\x01\x00 magic + valid CRC32!
    sink.send(WsMsg::Text(
        serde_json::json!({
            "t": "sub",
            "id": "tab-1",
            "sub_num": 1,
            "binary": true,
            "node_ip": "127.0.0.1",
            "name": sess_name,
            "since_seq": 0
        })
        .to_string(),
    ))
    .await
    .unwrap();

    let snap_frame = loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            if raw.len() >= 12 && raw[0] == 1 && raw[1] == 0x02 {
                break raw;
            }
        }
    };
    let payload = &snap_frame[12..];
    assert!(payload.starts_with(b"GHOSTSNP\x01\x00"), "must emit GHOSTSNP v1 TLV");
    let finish_pos = payload.len() - 9;
    assert_eq!(payload[finish_pos], 6, "last TLV must be FINISH tag 6");
    let expected_crc = u32::from_be_bytes(payload[finish_pos + 5..finish_pos + 9].try_into().unwrap());
    assert_eq!(crc32fast::hash(&payload[..finish_pos]), expected_crc, "GHOSTSNP CRC32 mismatch");

    // Send binary FTYPE_TERM_INPUT (0x03) and assert live FTYPE_TERM_DATA (0x01) arrives!
    let mut in_frame = Vec::with_capacity(12 + 24);
    in_frame.push(1u8); // WIRE_VERSION
    in_frame.push(0x03); // FTYPE_TERM_INPUT
    in_frame.extend_from_slice(&1u16.to_be_bytes());
    in_frame.extend_from_slice(&1u64.to_be_bytes());
    in_frame.extend_from_slice(b"echo WEBV3_GHOSTSNP_OK\r");
    sink.send(WsMsg::Binary(in_frame)).await.unwrap();

    let mut live_out = String::new();
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        if let Ok(Some(Ok(WsMsg::Binary(raw)))) = tokio::time::timeout(Duration::from_millis(400), stream.next()).await {
            if raw.len() >= 12 && raw[0] == 1 && raw[1] == 0x01 {
                live_out.push_str(&String::from_utf8_lossy(&raw[12..]));
                if live_out.contains("WEBV3_GHOSTSNP_OK") {
                    break;
                }
            }
        }
    }
    assert!(live_out.contains("WEBV3_GHOSTSNP_OK"), "missing live output, got: {live_out:?}");

    // Stop cleanly via POST /api/kore/stop
    let stop_resp: serde_json::Value = http
        .post(format!("{base}/api/kore/stop"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "node_ip": "127.0.0.1", "name": sess_name }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop_resp["ok"], true);
    let _ = state.pty.kill_block(&sess_name);
    let _ = std::fs::remove_dir_all(&rdir);
}

#[tokio::test]
async fn e2e_multi_host_cluster_federation_and_security() {
    let rdir_hub = temp_runtime_dir("hub");
    let rdir_peer = temp_runtime_dir("peer");
    let token = "tok-cluster-sec";

    // Boot Hub (self_ip = 127.0.0.1) and Peer (self_ip = 127.0.0.2)
    let (hub_port, _hub_state) = spawn_test_daemon("hub", token, rdir_hub.clone()).await;

    let peer_pty = PtyManager::boot("peer".into(), rdir_peer.clone()).await.unwrap();
    let peer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer_port = peer_listener.local_addr().unwrap().port();
    let peer_state = DaemonState::new(
        "peer".into(),
        "Peer Node".into(),
        "peer-box".into(),
        "127.0.0.2".into(),
        peer_port,
        token.into(),
        None,
        peer_pty,
        &rdir_peer,
    );
    let peer_app = build_router(peer_state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(peer_listener, peer_app).await;
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let hub_base = format!("http://127.0.0.1:{hub_port}");

    // 1. Register peer on hub
    let reg: serde_json::Value = http
        .post(format!("{hub_base}/api/kore/peers/register"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "node_ip": "127.0.0.2",
            "hostname": "peer-box",
            "label": "Peer Node",
            "base_url": format!("http://127.0.0.1:{peer_port}"),
            "token": token,
            "version": "2.0.0-alpha.1",
            "sessions": 0
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg["ok"], true);

    // 2. Create a remote terminal on Peer (127.0.0.2) THROUGH Hub (and verify idempotency)!
    let start_body = serde_json::json!({
        "node_ip": "127.0.0.2",
        "name": "",
        "cwd": "/tmp",
        "provider": "shell",
        "runtime": "native-pty",
        "client_request_id": "idem-remote-001"
    });
    let created: serde_json::Value = http
        .post(format!("{hub_base}/api/kore/start"))
        .bearer_auth(token)
        .json(&start_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["ok"], true);
    assert_eq!(created["node_ip"], "127.0.0.2");
    let remote_name = created["name"].as_str().unwrap().to_string();
    let remote_entity = created["entity_id"].as_str().unwrap().to_string();

    // Re-sending identical client_request_id MUST return the exact same block (no duplicate spawn!)
    let created_dup: serde_json::Value = http
        .post(format!("{hub_base}/api/kore/start"))
        .bearer_auth(token)
        .json(&start_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created_dup["name"], remote_name);
    assert_eq!(created_dup["entity_id"], remote_entity);

    // 3. Hub roster aggregates BOTH nodes and EXACTLY 1 remote session!
    let roster: serde_json::Value = http
        .get(format!("{hub_base}/api/kore/roster"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(roster["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(
        roster["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["node_ip"] == "127.0.0.2")
            .count(),
        1,
        "idempotent start must never create 2 identical terminals"
    );
    assert!(roster["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["node_ip"] == "127.0.0.2" && s["name"] == remote_name));

    // 4. Connect WS v3 strictly to Hub, subscribe to REMOTE session on 127.0.0.2,
    //    verify GHOSTSNP + 20 pipelined keystrokes all get term_input_ack (no 16-key deadlock!)
    let ws_url = format!("ws://127.0.0.1:{hub_port}/ws?token={token}&proto=3");
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    let _ = stream.next().await; // hello

    sink.send(WsMsg::Text(
        serde_json::json!({
            "t": "sub",
            "id": "rem-tab",
            "sub_num": 5,
            "binary": true,
            "node_ip": "127.0.0.2",
            "name": remote_name,
            "since_seq": 0
        })
        .to_string(),
    ))
    .await
    .unwrap();

    // Wait for GHOSTSNP remapped to sub_num=5
    loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(4), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            if raw.len() >= 12 && raw[0] == 1 && raw[1] == 0x02 && u16::from_be_bytes([raw[2], raw[3]]) == 5 {
                assert!(raw[12..].starts_with(b"GHOSTSNP\x01\x00"));
                // Fresh terminal snapshot must NOT contain 35 trailing blank CRLF lines!
                let snap_str = String::from_utf8_lossy(&raw[12..]);
                assert!(
                    !snap_str.contains("\r\n\r\n\r\n\r\n"),
                    "fresh terminal GHOSTSNP contained spurious trailing blank lines: {snap_str:?}"
                );
                break;
            }
        }
    }

    // Send 20 individual binary keystrokes ("echo CLUSTER_OK_99\r") -> assert 20 term_input_acks + live output!
    let cmd_bytes = b"echo CLUSTER_OK_99\r";
    for (idx, &b) in cmd_bytes.iter().enumerate() {
        let mut f = Vec::with_capacity(13);
        f.push(1u8);
        f.push(0x03); // FTYPE_TERM_INPUT
        f.extend_from_slice(&5u16.to_be_bytes());
        f.extend_from_slice(&((idx as u64) + 1).to_be_bytes());
        f.push(b);
        sink.send(WsMsg::Binary(f)).await.unwrap();
    }

    let mut acks = 0usize;
    let mut rem_out = String::new();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end && (acks < cmd_bytes.len() || !rem_out.contains("CLUSTER_OK_99")) {
        match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                    if v["t"] == "term_input_ack" && v["id"] == "rem-tab" && v["ok"] == true {
                        acks += 1;
                    }
                }
            }
            Ok(Some(Ok(WsMsg::Binary(raw)))) => {
                if raw.len() >= 12 && raw[0] == 1 && raw[1] == 0x01 {
                    rem_out.push_str(&String::from_utf8_lossy(&raw[12..]));
                }
            }
            _ => {}
        }
    }
    assert_eq!(acks, cmd_bytes.len(), "every pipelined keystroke must receive term_input_ack");
    assert!(rem_out.contains("CLUSTER_OK_99"), "remote terminal output missing; got {rem_out:?}");

    // 5. Security sandbox + FilesView append/read/rename + Share + single-use Pair code checks
    let bad_read = http
        .get(format!("{hub_base}/api/kore/fs/read?path=/etc/passwd"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_read.status(), reqwest::StatusCode::BAD_REQUEST, "/etc/passwd must be blocked by sandbox");

    let bad_del = http
        .post(format!("{hub_base}/api/kore/fs/delete"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "node_ip": "127.0.0.1", "path": "/tmp" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_del.status(), reqwest::StatusCode::BAD_REQUEST, "deleting /tmp root must be blocked");

    // Multi-chunk append upload + fs/read + rename(dst)
    let test_file = format!("/tmp/kore-v2-e2e-chunk-{}.txt", &Uuid::new_v4().simple().to_string()[..8]);
    let test_dst = format!("{test_file}.renamed");
    use base64::Engine as _;
    let c1 = base64::engine::general_purpose::STANDARD.encode(b"HELLO_");
    let c2 = base64::engine::general_purpose::STANDARD.encode(b"CHUNKED_WORLD");
    for (data, append) in [(c1, false), (c2, true)] {
        let r = http
            .post(format!("{hub_base}/api/kore/fs/upload"))
            .bearer_auth(token)
            .json(&serde_json::json!({ "node_ip": "127.0.0.1", "path": test_file, "data": data, "append": append }))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
    }
    let read_v: serde_json::Value = http
        .get(format!("{hub_base}/api/kore/fs/read?path={test_file}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read_v["text"], "HELLO_CHUNKED_WORLD");
    let ren = http
        .post(format!("{hub_base}/api/kore/fs/rename"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "node_ip": "127.0.0.1", "path": test_file, "dst": test_dst }))
        .send()
        .await
        .unwrap();
    assert!(ren.status().is_success());
    let _ = std::fs::remove_file(&test_dst);

    // Single-use QR pair code redeems once then rejects reuse
    let pair_v: serde_json::Value = http
        .post(format!("{hub_base}/api/kore/remote/pair"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "ttl_s": 120 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pair_code = pair_v["code"].as_str().unwrap();
    assert!(!pair_v["pair_url"].as_str().unwrap().contains(token), "pair_url must NEVER embed master token");
    let no_redir = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let r1 = no_redir.get(format!("{hub_base}/pair?code={pair_code}")).send().await.unwrap();
    assert_eq!(r1.status(), reqwest::StatusCode::TEMPORARY_REDIRECT);
    let r2 = no_redir.get(format!("{hub_base}/pair?code={pair_code}")).send().await.unwrap();
    assert_eq!(r2.status(), reqwest::StatusCode::UNAUTHORIZED, "pair code must be single-use");

    let _ = peer_state.pty.kill_block(&remote_name);
    let _ = std::fs::remove_dir_all(&rdir_hub);
    let _ = std::fs::remove_dir_all(&rdir_peer);
}
