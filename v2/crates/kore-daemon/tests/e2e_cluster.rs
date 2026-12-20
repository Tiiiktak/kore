//! End-to-end multi-host cluster federation, WS v2 remote bridge, FS sandbox,
//! idempotent block creation, promote, and single-use QR pair code tests.

mod common;

use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use kore_daemon::server::{build_router, DaemonState};
use kore_daemon::ws::{
    pack_frame, unpack_frame, FTYPE_TERM_DATA, FTYPE_TERM_INPUT, FTYPE_TERM_VIEWPORT,
};
use kore_proto::snapshot::ViewportSnapshot;
use kore_pty::PtyManager;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_runtime_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kore-v2-cluster-{tag}-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
    dir
}

#[tokio::test]
async fn e2e_multi_host_cluster_federation_and_security() {
    let rdir_hub = temp_runtime_dir("hub");
    let rdir_peer = temp_runtime_dir("peer");
    let mut guard_hub = common::TestRuntimeGuard::new(rdir_hub.clone());
    let mut guard_peer = common::TestRuntimeGuard::new(rdir_peer.clone());
    let token = "tok-cluster-v2";

    // Boot Hub (127.0.0.1) and Peer (127.0.0.2)
    let hub_pty = PtyManager::boot("hub".into(), rdir_hub.clone()).await.unwrap();
    guard_hub.track(hub_pty.clone());
    let hub_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_port = hub_l.local_addr().unwrap().port();
    let hub_state = DaemonState::new(
        "hub".into(),
        "Hub".into(),
        "hub-box".into(),
        "127.0.0.1".into(),
        hub_port,
        token.into(),
        None,
        None,
        hub_pty,
        &rdir_hub,
    );
    let hub_app = build_router(hub_state);
    tokio::spawn(async move {
        let _ = axum::serve(hub_l, hub_app).await;
    });

    let peer_pty = PtyManager::boot("peer".into(), rdir_peer.clone()).await.unwrap();
    guard_peer.track(peer_pty.clone());
    let peer_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer_port = peer_l.local_addr().unwrap().port();
    let peer_state = DaemonState::new(
        "peer".into(),
        "Peer Node".into(),
        "peer-box".into(),
        "127.0.0.2".into(),
        peer_port,
        token.into(),
        None,
        None,
        peer_pty,
        &rdir_peer,
    );
    let peer_app = build_router(peer_state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(peer_l, peer_app).await;
    });

    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let hub_base = format!("http://127.0.0.1:{hub_port}");

    // 1. Register peer via POST /api/v2/peers/register
    let reg: Value = http
        .post(format!("{hub_base}/api/v2/peers/register"))
        .bearer_auth(token)
        .json(&json!({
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

    // 2. Idempotent remote block creation via POST /api/v2/blocks
    let start_body = json!({
        "node_ip": "127.0.0.2",
        "cwd": "/tmp",
        "provider": "shell",
        "ephemeral": true,
        "client_request_id": "idem-v2-001"
    });
    let created: Value = http
        .post(format!("{hub_base}/api/v2/blocks"))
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
    assert_eq!(created["ephemeral"], true);
    let remote_name = created["name"].as_str().unwrap().to_string();
    let remote_entity = created["entity_id"].as_str().unwrap().to_string();

    let created_dup: Value = http
        .post(format!("{hub_base}/api/v2/blocks"))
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

    // 3. Promote remote block via POST /api/v2/blocks/promote -> ephemeral=false
    let prom: Value = http
        .post(format!("{hub_base}/api/v2/blocks/promote"))
        .bearer_auth(token)
        .json(&json!({ "node_ip": "127.0.0.2", "name": remote_name }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prom["ok"], true);
    assert_eq!(prom["ephemeral"], false);

    // 4. Roster aggregates both nodes + exact 1 promoted remote session
    let roster: Value = http
        .get(format!("{hub_base}/api/v2/roster"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(roster["nodes"].as_array().unwrap().len(), 2);
    let remote_sessions: Vec<&Value> = roster["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["node_ip"] == "127.0.0.2")
        .collect();
    assert_eq!(remote_sessions.len(), 1);
    assert_eq!(remote_sessions[0]["ephemeral"], false);

    // 5. Unified WS v2 remote bridge: KORESNP1 remapped to sub_id=5 + 20 pipelined ACKs!
    let ws_url = format!("ws://127.0.0.1:{hub_port}/ws?token={token}");
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({
            "t": "hello",
            "api_revision": 1,
            "client": { "kind": "app", "platform": "linux", "instance_id": "cluster-test" }
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let _welcome = stream.next().await;

    sink.send(WsMsg::Text(
        json!({
            "t": "sub",
            "id": "rem-tab",
            "sub_id": 5,
            "node_ip": "127.0.0.2",
            "name": remote_name,
            "since_seq": 0,
            "want_scrollback": false
        })
        .to_string(),
    ))
    .await
    .unwrap();

    loop {
        if let WsMsg::Binary(raw) = tokio::time::timeout(Duration::from_secs(4), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
        {
            if let Some((FTYPE_TERM_VIEWPORT, 5, _, pl)) = unpack_frame(&raw) {
                let snap = ViewportSnapshot::from_bytes(pl).unwrap();
                assert!(!snap.viewport_ansi.contains("\r\n\r\n\r\n\r\n"));
                break;
            }
        }
    }

    let cmd_bytes = b"echo CLUSTER_V2_OK9\r";
    for (idx, &b) in cmd_bytes.iter().enumerate() {
        sink.send(WsMsg::Binary(
            pack_frame(FTYPE_TERM_INPUT, 5, (idx as u64) + 1, &[b]).to_vec(),
        ))
        .await
        .unwrap();
    }

    let mut acks = 0usize;
    let mut rem_out = String::new();
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end && (acks < cmd_bytes.len() || !rem_out.contains("CLUSTER_V2_OK9")) {
        match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    if v["t"] == "term_input_ack"
                        && v["id"] == "rem-tab"
                        && v["sub_id"] == 5
                        && v["ok"] == true
                    {
                        acks += 1;
                    }
                }
            }
            Ok(Some(Ok(WsMsg::Binary(raw)))) => {
                if let Some((FTYPE_TERM_DATA, 5, _, pl)) = unpack_frame(&raw) {
                    rem_out.push_str(&String::from_utf8_lossy(pl));
                }
            }
            _ => {}
        }
    }
    assert_eq!(acks, cmd_bytes.len());
    assert!(rem_out.contains("CLUSTER_V2_OK9"), "got: {rem_out:?}");

    // 6. FS sandbox + chunked upload/read/rename + single-use pair code
    let bad_read = http
        .get(format!("{hub_base}/api/v2/fs/read?path=/etc/passwd"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_read.status(), reqwest::StatusCode::BAD_REQUEST);

    let bad_del = http
        .post(format!("{hub_base}/api/v2/fs/delete"))
        .bearer_auth(token)
        .json(&json!({ "node_ip": "127.0.0.1", "path": "/tmp" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_del.status(), reqwest::StatusCode::BAD_REQUEST);

    let test_file = format!("/tmp/kore-v2-chunk-{}.txt", &Uuid::new_v4().simple().to_string()[..8]);
    let test_dst = format!("{test_file}.renamed");
    let c1 = base64::engine::general_purpose::STANDARD.encode(b"HELLO_");
    let c2 = base64::engine::general_purpose::STANDARD.encode(b"V2_WORLD");
    for (data_b64, append) in [(c1, false), (c2, true)] {
        let r = http
            .post(format!("{hub_base}/api/v2/fs/upload"))
            .bearer_auth(token)
            .json(&json!({ "path": test_file, "data_b64": data_b64, "append": append }))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_success());
    }
    let read_v: Value = http
        .get(format!("{hub_base}/api/v2/fs/read?path={test_file}"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(read_v["content"], "HELLO_V2_WORLD");

    let ren = http
        .post(format!("{hub_base}/api/v2/fs/rename"))
        .bearer_auth(token)
        .json(&json!({ "path": test_file, "dst": test_dst }))
        .send()
        .await
        .unwrap();
    assert!(ren.status().is_success());
    let _ = std::fs::remove_file(&test_dst);

    // Single-use device pairing via `/api/v2/pair` + `/api/v2/pair/claim` (legacy `/api/v2/remote/pair` purged in v2.1.0).
    let pair_v: Value = http
        .post(format!("{hub_base}/api/v2/pair"))
        .bearer_auth(token)
        .json(&json!({ "ttl_s": 120, "addrs": [hub_base] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let code = pair_v["code"].as_str().unwrap();
    assert!(!pair_v["uri"].as_str().unwrap().contains(token));
    let r1 = http
        .post(format!("{hub_base}/api/v2/pair/claim"))
        .json(&json!({ "code": code, "device_name": "ClusterTest", "client_kind": "cli" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), reqwest::StatusCode::OK);
    let r2 = http
        .post(format!("{hub_base}/api/v2/pair/claim"))
        .json(&json!({ "code": code, "device_name": "ClusterTest", "client_kind": "cli" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), reqwest::StatusCode::UNAUTHORIZED);

    let _ = peer_state.pty.kill_block(&remote_name);
    let _ = std::fs::remove_dir_all(&rdir_hub);
    let _ = std::fs::remove_dir_all(&rdir_peer);
}
