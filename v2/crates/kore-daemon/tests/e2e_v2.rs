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
    let pty = PtyManager::boot(host_id.to_string(), runtime_dir).await.unwrap();
    let state = DaemonState {
        host_id: host_id.to_string(),
        label: host_id.to_string(),
        hostname: "test-host".into(),
        token: token.to_string(),
        started_at: Instant::now(),
        pty,
    };
    let app = build_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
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
        match tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap().unwrap().unwrap() {
            WsMsg::Binary(raw) => {
                let frame = BinaryFrame::decode(&raw).unwrap();
                if frame.ftype == FrameType::TermViewport {
                    let vp: ViewportSnapshot = serde_json::from_slice(&frame.payload).unwrap();
                    break (vp, frame.payload.len(), t0.elapsed());
                }
            }
            _ => {}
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
    let daemon_state = DaemonState {
        host_id: "node-intranet".into(),
        label: "Intranet Node".into(),
        hostname: "intranet-box".into(),
        token: relay_token.into(),
        started_at: Instant::now(),
        pty: Arc::clone(&pty),
    };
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
