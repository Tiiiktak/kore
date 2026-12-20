//! Real-PTY, real-WS E2E tests verifying `TERM_INPUT` (`0x03` & `"term_input"`) `client_seq`
//! deduplication across same-connection retries, WS reconnects (`hello.client_id`),
//! fresh client restarts, unsequenced (`client_seq == 0`) writes, and daemon `boot_id` changes.

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::model::PaneSize;
use kore_proto::wire::{BinaryFrame, FrameType};
use kore_pty::{CreateBlockOpts, PtyManager};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_runtime_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kore-v2-dedup-{tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
    dir
}

async fn spawn_test_daemon(token: &str, rdir: PathBuf) -> (SocketAddr, DaemonState) {
    let pty = PtyManager::boot("host-dedup".into(), rdir.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = DaemonState::new(
        "host-dedup".into(),
        "host-dedup".into(),
        "host-dedup".into(),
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

async fn wait_for_ack<S>(stream: &mut S, expect_seq: u64) -> Value
where
    S: futures_util::Stream<Item = Result<WsMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        if let Ok(Some(Ok(WsMsg::Text(t)))) =
            tokio::time::timeout(Duration::from_millis(400), stream.next()).await
        {
            if let Ok(v) = serde_json::from_str::<Value>(&t) {
                if v["t"] == "term_input_ack" && v["client_seq"].as_u64() == Some(expect_seq) {
                    return v;
                }
            }
        }
    }
    panic!("timed out waiting for term_input_ack seq={expect_seq}");
}

#[tokio::test]
async fn e2e_term_input_dedup_across_same_conn_reconnect_restart_and_zero_seq() {
    let rdir = temp_runtime_dir("ws");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-dedup-v2";
    let (addr, state) = spawn_test_daemon(token, rdir.clone()).await;
    guard.track(state.pty.clone());

    let marker_file = rdir.join("executed.log");
    let blk = state
        .pty
        .create_block(CreateBlockOpts {
            name: Some("kore-dedup-test".into()),
            session_id: None,
            cwd: Some("/tmp".into()),
            command: Some(vec!["/bin/sh".into()]),
            size: Some(PaneSize::clamped(80, 24, 640, 384)),
            env: Vec::new(),
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;

    // --- 1. WS #1 with stable client_id: binary seq=10 + duplicate binary seq=10 + duplicate text seq=10 ---
    let ws_url = format!("ws://{addr}/ws?token={token}");
    let (ws1, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink1, mut stream1) = ws1.split();
    sink1
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": 1,
                "client": { "kind": "app", "platform": "macos", "instance_id": "apple-client-1" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let welcome1: Value = match stream1.next().await.unwrap().unwrap() {
        WsMsg::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected welcome text, got {other:?}"),
    };
    assert_eq!(welcome1["t"], "welcome");
    let boot_id_1 = welcome1["boot_id"].as_str().unwrap().to_string();
    let cid_1 = welcome1["client"]["id"].as_str().unwrap().to_string();
    assert!(boot_id_1.starts_with("boot_"));

    sink1
        .send(WsMsg::Text(
            json!({ "t": "sub", "id": "p1", "sub_id": 1, "name": blk.id, "since_seq": 0 }).to_string(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let cmd1 = format!("echo SEQ10_ONCE >> {}\n", marker_file.display());
    let f10 = BinaryFrame::new(FrameType::TermInput, 1, 10, cmd1.clone().into_bytes()).encode();
    sink1.send(WsMsg::Binary(f10.to_vec())).await.unwrap();
    let ack1 = wait_for_ack(&mut stream1, 10).await;
    assert_eq!(ack1["ok"], true);
    assert_eq!(ack1["deduped"], false);

    // Duplicate binary seq=10 on same connection -> deduped!
    sink1.send(WsMsg::Binary(f10.to_vec())).await.unwrap();
    let ack2 = wait_for_ack(&mut stream1, 10).await;
    assert_eq!(ack2["ok"], true);
    assert_eq!(ack2["deduped"], true);

    // Duplicate text "term_input" seq=10 on same connection -> ALSO deduped!
    sink1
        .send(WsMsg::Text(
            json!({ "t": "term_input", "id": "p1", "data": cmd1, "client_seq": 10 }).to_string(),
        ))
        .await
        .unwrap();
    let ack3 = wait_for_ack(&mut stream1, 10).await;
    assert_eq!(ack3["ok"], true);
    assert_eq!(ack3["deduped"], true);

    // Drop WS #1 (simulate network disconnect)
    drop(sink1);
    drop(stream1);
    tokio::time::sleep(Duration::from_millis(150)).await;

    // --- 2. WS #2 reconnects WITHOUT reconnect_token (fresh client_id!) but SAME instance_id -> MUST dedup! ---
    let (ws2, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink2, mut stream2) = ws2.split();
    sink2
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": 1,
                "client": { "kind": "app", "platform": "macos", "instance_id": "apple-client-1" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let welcome2: Value = match stream2.next().await.unwrap().unwrap() {
        WsMsg::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected welcome text, got {other:?}"),
    };
    assert_eq!(welcome2["t"], "welcome");
    assert_eq!(welcome2["boot_id"], boot_id_1);
    assert_ne!(
        welcome2["client"]["id"].as_str().unwrap(),
        cid_1,
        "fresh connection without reconnect_token mints a new client_id yet keeps instance_id dedup"
    );

    sink2
        .send(WsMsg::Text(
            json!({ "t": "sub", "id": "p1", "sub_id": 2, "name": blk.id, "since_seq": 0 }).to_string(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let f10_re = BinaryFrame::new(FrameType::TermInput, 2, 10, cmd1.into_bytes()).encode();
    sink2.send(WsMsg::Binary(f10_re.to_vec())).await.unwrap();
    let ack_re = wait_for_ack(&mut stream2, 10).await;
    assert_eq!(ack_re["ok"], true);
    assert_eq!(ack_re["deduped"], true);

    // Unsequenced client_seq=0 sent twice -> BOTH must execute!
    let cmd0 = format!("echo ZERO_SEQ >> {}\n", marker_file.display());
    let f0 = BinaryFrame::new(FrameType::TermInput, 2, 0, cmd0.into_bytes()).encode();
    sink2.send(WsMsg::Binary(f0.to_vec())).await.unwrap();
    let ack0a = wait_for_ack(&mut stream2, 0).await;
    assert_eq!(ack0a["ok"], true);
    assert_eq!(ack0a["deduped"], false);
    sink2.send(WsMsg::Binary(f0.to_vec())).await.unwrap();
    let ack0b = wait_for_ack(&mut stream2, 0).await;
    assert_eq!(ack0b["ok"], true);
    assert_eq!(ack0b["deduped"], false);

    drop(sink2);
    drop(stream2);

    // --- 3. WS #3 fresh client restart (NEW instance_id) reusing seq=10 -> NOT deduped! ---
    let (ws3, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink3, mut stream3) = ws3.split();
    sink3
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": 1,
                "client": { "kind": "app", "platform": "macos", "instance_id": "apple-client-2" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let welcome3: Value = match stream3.next().await.unwrap().unwrap() {
        WsMsg::Text(t) => serde_json::from_str(&t).unwrap(),
        other => panic!("expected welcome text, got {other:?}"),
    };
    assert_eq!(welcome3["t"], "welcome");
    sink3
        .send(WsMsg::Text(
            json!({ "t": "sub", "id": "p1", "sub_id": 1, "name": blk.id, "since_seq": 0 }).to_string(),
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let cmd2 = format!("echo NEW_CLIENT_SEQ10 >> {}\n", marker_file.display());
    let f10_new = BinaryFrame::new(FrameType::TermInput, 1, 10, cmd2.clone().into_bytes()).encode();
    sink3.send(WsMsg::Binary(f10_new.to_vec())).await.unwrap();
    let ack_new = wait_for_ack(&mut stream3, 10).await;
    assert_eq!(ack_new["ok"], true);
    assert_eq!(ack_new["deduped"], false);

    // --- 4. A duplicate hello on the same connection is rejected and must NOT re-key input dedup ---
    sink3
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": 1,
                "client": { "kind": "app", "platform": "macos", "instance_id": "attacker-rebind" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let dup_err: Value = loop {
        match tokio::time::timeout(Duration::from_secs(3), stream3.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            WsMsg::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["t"] == "err" {
                    break v;
                }
            }
            _ => continue,
        }
    };
    assert_eq!(dup_err["code"], "bad_request");
    let f10_rebound = BinaryFrame::new(FrameType::TermInput, 1, 10, cmd2.into_bytes()).encode();
    sink3.send(WsMsg::Binary(f10_rebound.to_vec())).await.unwrap();
    let ack_rebound = wait_for_ack(&mut stream3, 10).await;
    assert_eq!(ack_rebound["ok"], true);
    assert_eq!(
        ack_rebound["deduped"], true,
        "duplicate hello must not bypass the original instance_id dedup window"
    );

    // Wait for shell to flush marker_file and verify EXACT line counts
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(&marker_file) {
            if raw.lines().count() >= 4 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let final_raw = std::fs::read_to_string(&marker_file).unwrap_or_default();
    let final_lines: Vec<&str> = final_raw.lines().collect();
    assert_eq!(
        final_lines.iter().filter(|&&l| l == "SEQ10_ONCE").count(),
        1,
        "SEQ10_ONCE must execute EXACTLY once despite 4 transmissions! got: {final_lines:?}"
    );
    assert_eq!(
        final_lines.iter().filter(|&&l| l == "ZERO_SEQ").count(),
        2,
        "client_seq=0 must execute both times! got: {final_lines:?}"
    );
    assert_eq!(
        final_lines.iter().filter(|&&l| l == "NEW_CLIENT_SEQ10").count(),
        1,
        "fresh client_id must NOT collide with previous client's seq=10! got: {final_lines:?}"
    );

    // --- 5. Verify daemon restart produces a fresh boot_id ---
    let rdir2 = temp_runtime_dir("ws-boot2");
    let mut guard2 = common::TestRuntimeGuard::new(rdir2.clone());
    let (_, state2) = spawn_test_daemon(token, rdir2.clone()).await;
    guard2.track(state2.pty.clone());
    assert_ne!(state.boot_id, state2.boot_id);
}
