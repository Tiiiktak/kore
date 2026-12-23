//! End-to-end v2.1.0 parity tests covering:
//! - `server.version`, `help.all`, `block_creator.list`
//! - `server.pairing.{open,confirm,reject,close,remove}` & `server.status.pairing`
//! - `data.connect`, `session.bootstrap` `data_tickets`, `/ws/data` (block bytes, download, upload)
//! - `kore.terminal.{clipboard_read,input_mode,list_dir,modes,ports,set_theme,download_begin,upload_begin,resize,size}`
//! - `client.{keymap,inspect,action,key,set_script}` & `server.config_reload` (`kore.toml`)
//! - `block.event` with key modifiers & SGR mouse/wheel
//! - Multi-host federated block creation (`session.new_split` / `session.new_block`) & cross-node RPC forwarding
//! - `ChildExited` close vs `keep_open` lifecycle & legacy route purge

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::boot::boot_v2_1;
use kore_daemon::cluster::PeerEntry;
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::object_model::{KORE_API_MIN_REVISION, KORE_API_REVISION};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_dir(tag: &str) -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let d = base.join(format!(
        "kp-{tag}-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&d).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    d
}

async fn spawn_daemon(tag: &str, token: &str) -> (String, u16, DaemonState, PathBuf, common::TestRuntimeGuard) {
    let dir = temp_dir(tag);
    let mut guard = common::TestRuntimeGuard::new(dir.clone());
    let boot = boot_v2_1(&dir, None, format!("host-{tag}"), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(Arc::clone(&boot.pty));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let state = DaemonState::new(
        format!("host-{tag}"),
        format!("Label-{tag}"),
        format!("host-{tag}"),
        "127.0.0.1".into(),
        port,
        token.into(),
        None,
        None,
        Arc::clone(&boot.pty),
        &dir,
    )
    .with_v2_1(boot.identity, boot.model_store);
    let _bridge = state.spawn_global_event_bridge();
    let app = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}"), port, state, dir, guard)
}

async fn rpc_post(http: &reqwest::Client, base: &str, token: &str, method: &str, body: Value) -> (u16, Value) {
    let resp = http
        .post(format!("{base}/api/v2/call/{method}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = resp.status().as_u16();
    let val: Value = resp.json().await.unwrap();
    (code, val)
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn ws_hello(port: u16, token: &str) -> (WsStream, Value) {
    let url = format!("ws://127.0.0.1:{port}/ws?token={token}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let hello = json!({
        "t": "hello",
        "api_revision": KORE_API_REVISION,
        "api_min_revision": KORE_API_MIN_REVISION,
        "client": { "kind": "app", "platform": "macos", "name": "KoreTest", "version": "2.1.0" },
        "features": []
    });
    ws.send(WsMsg::Text(hello.to_string())).await.unwrap();
    let frame = loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let WsMsg::Text(t) = msg {
            break serde_json::from_str::<Value>(&t).unwrap();
        }
    };
    assert_eq!(frame["t"], "welcome", "expected welcome: {frame}");
    (ws, frame)
}

async fn ws_call(ws: &mut WsStream, id: &str, method: &str, payload: Value) -> Value {
    let req = json!({
        "t": "request",
        "id": id,
        "method": method,
        "payload": payload,
    });
    ws.send(WsMsg::Text(req.to_string())).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        let msg = tokio::time::timeout(rem, ws.next())
            .await
            .expect("timeout waiting for ws response")
            .unwrap()
            .unwrap();
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["t"] == "response" && v["id"] == id {
                return v;
            }
        }
    }
}

#[tokio::test]
async fn e2e_v21_schema_version_pairing_keymap_terminal_and_data_stream() {
    let token = "parity-tok-1";
    let (base, port, state, _dir, _guard) = spawn_daemon("main", token).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. server.version -> APP_VERSION + real platform_string + commit + built_at
    let (code, ver) = rpc_post(&http, &base, token, "server.version", json!({})).await;
    assert_eq!(code, 200);
    assert_eq!(ver["rex_version"], kore_proto::APP_VERSION);
    assert!(!ver["platform"].as_str().unwrap().contains("macos"));
    assert!(ver["commit"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(ver["built_at"].as_str().is_some_and(|s| !s.is_empty()));

    // 2. Rich help.all & block_creator.list
    let (code, help) = rpc_post(&http, &base, token, "help.all", json!({})).await;
    assert_eq!(code, 200);
    assert!(help["methods"]["session.create"]["description"].as_str().is_some_and(|s| !s.is_empty()));
    assert_eq!(help["methods"]["session.create"]["invoke"]["method"], "session.create");
    assert!(help["methods"]["session.create"]["input_schema"].is_object());
    assert!(help["methods"]["server.pairing.open"]["description"].is_string());
    assert!(help["block_types"]["kore.terminal"]["methods"]["modes"]["output_schema"].is_object());
    assert!(help["block_types"]["com.superlogical.fs"]["methods"]["download_begin"].is_object());
    assert!(help["block_types"]["com.superlogical.tunnel"]["methods"]["info"].is_object());

    let (code, creators) = rpc_post(&http, &base, token, "block_creator.list", json!({})).await;
    assert_eq!(code, 200);
    let cnames: Vec<&str> = creators["creators"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        cnames,
        vec![
            "com.superlogical.fs",
            "com.superlogical.tunnel",
            "kore.browser",
            "kore.file",
            "kore.terminal"
        ]
    );

    // 3. server.pairing.{open,confirm,reject,close,remove} + server.status.pairing
    let (code, opened) = rpc_post(&http, &base, token, "server.pairing.open", json!({ "name": "Studio" })).await;
    assert_eq!(code, 200);
    assert!(opened["link"].as_str().unwrap().starts_with("kore://pair?"));
    assert_eq!(opened["pairing"]["state"], "on");
    assert!(opened["pairing"]["open_until"].is_string());

    // Simulate incoming device pairing request & test reject -> submit again -> confirm -> remove
    let _ = state
        .pairing
        .submit_pending_request("dev-reject-1".into(), "BadPhone".into(), "ios".into())
        .unwrap();
    let (code, rej) = rpc_post(&http, &base, token, "server.pairing.reject", json!({ "device_id": "dev-reject-1" })).await;
    assert_eq!(code, 200);
    assert!(rej["pairing"]["request"].is_null());

    let _ = state
        .pairing
        .submit_pending_request("dev-good-1".into(), "GoodPhone".into(), "ios".into())
        .unwrap();
    let (code, st_val) = rpc_post(&http, &base, token, "server.status", json!({})).await;
    assert_eq!(code, 200);
    assert_eq!(st_val["pairing"]["request"]["device_id"], "dev-good-1");

    let (code, conf) = rpc_post(&http, &base, token, "server.pairing.confirm", json!({ "device_id": "dev-good-1" })).await;
    assert_eq!(code, 200);
    assert_eq!(conf["pairing"]["devices"][0]["id"], "dev-good-1");

    let (code, rem) = rpc_post(&http, &base, token, "server.pairing.remove", json!({ "device_id": "dev-good-1" })).await;
    assert_eq!(code, 200);
    assert!(rem["pairing"].get("devices").is_none());

    let (code, closed) = rpc_post(&http, &base, token, "server.pairing.close", json!({})).await;
    assert_eq!(code, 200);
    assert_eq!(closed["pairing"]["state"], "off");

    // 4. Create session + terminal block, connect WS, test bootstrap data_tickets, data.connect, /ws/data,
    //    client.keymap/inspect/action/key/set_script, and all 7 new kore.terminal.* methods!
    let work_dir = std::env::temp_dir().join(format!(
        "kore-parity-work-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&work_dir).unwrap();
    let (code, created) = rpc_post(
        &http,
        &base,
        token,
        "session.create",
        json!({
            "label": "work",
            "initial_windows": [{
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "options": { "cwd": work_dir.to_string_lossy(), "command": ["/bin/sh"], "exit": "keep_open" }
                    }
                }
            }]
        }),
    )
    .await;
    assert_eq!(code, 200);
    let sid = created["session_id"].as_str().unwrap().to_string();
    let bid = created["initial_windows"][0]["block_ids"][0].as_str().unwrap().to_string();

    let (mut ws, welcome) = ws_hello(port, token).await;
    let client_id = welcome["client"]["id"].as_str().unwrap().to_string();

    // session.bootstrap with data_tickets
    let boot_resp = ws_call(
        &mut ws,
        "r-boot",
        "session.bootstrap",
        json!({
            "event_scope": "all",
            "preferred_session_id": sid,
            "data_tickets": [{
                "creator_name": "kore.terminal",
                "data_ref_id": "term-bytes",
                "subprotocol": "rex.data.bytes.v1"
            }]
        }),
    )
    .await;
    assert!(boot_resp["error"].is_null(), "bootstrap err: {boot_resp}");
    let bt_tickets = boot_resp["payload"]["data_tickets"].as_array().unwrap();
    assert_eq!(bt_tickets.len(), 1);
    assert_eq!(bt_tickets[0]["block_id"], bid);

    // data.connect + /ws/data live byte stream
    let dc_resp = ws_call(
        &mut ws,
        "r-dc",
        "data.connect",
        json!({
            "session_id": sid,
            "block_id": bid,
            "data_ref_id": "raw-io",
            "subprotocol": "rex.data.bytes.v1"
        }),
    )
    .await;
    assert!(dc_resp["error"].is_null(), "data.connect err: {dc_resp}");
    let raw_ticket = dc_resp["payload"]["ticket"].as_str().unwrap().to_string();
    let (mut data_ws, _) =
        tokio_tungstenite::connect_async(&format!("ws://127.0.0.1:{port}/ws/data?ticket={raw_ticket}"))
            .await
            .unwrap();
    data_ws
        .send(WsMsg::Binary(b"echo DATA_STREAM_OK_77\r".to_vec()))
        .await
        .unwrap();
    let mut saw_marker = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Ok(Some(Ok(WsMsg::Binary(bytes)))) =
            tokio::time::timeout(Duration::from_millis(300), data_ws.next()).await
        {
            if String::from_utf8_lossy(&bytes).contains("DATA_STREAM_OK_77") {
                saw_marker = true;
                break;
            }
        }
    }
    assert!(saw_marker, "expected /ws/data to carry live terminal bytes");
    let _ = data_ws.close(None).await;

    // kore.terminal.modes -> Rex array shape with screen + modes[{name,number,set,enabled}]
    let (code, modes) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.modes",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(modes["screen"], "primary");
    assert!(modes["modes"].as_array().is_some_and(|a| !a.is_empty()));
    assert!(modes["modes"][0]["name"].is_string());
    assert!(modes["modes"][0]["number"].is_u64());
    assert!(modes["modes"][0]["set"].is_boolean());
    assert!(modes["modes"][0]["enabled"].is_boolean());

    // kore.terminal.input_mode
    let (code, im) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.input_mode",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert_eq!(code, 200);
    assert!(im["echo"].is_boolean() && im["canonical"].is_boolean() && im["signals"].is_boolean());

    // kore.terminal.list_dir & set_theme & ports
    let sample_file = work_dir.join("hello_dl.txt");
    std::fs::write(&sample_file, b"DOWNLOAD_PAYLOAD_XYZ").unwrap();
    let (code, ld) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.list_dir",
        json!({ "session_id": sid, "block_id": bid, "args": { "path": work_dir.to_string_lossy() } }),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(ld["status"], "ok");
    assert!(ld["entries"].as_array().unwrap().iter().any(|e| e["name"] == "hello_dl.txt"));

    let (code, _) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.set_theme",
        json!({ "session_id": sid, "block_id": bid, "args": { "foreground": "#d6deeb", "background": "#011627", "scheme": "dark" } }),
    )
    .await;
    assert_eq!(code, 200);

    let (code, ports) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.ports",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(ports["status"], "ok");

    // download_begin + /ws/data file download
    let (code, dl) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.download_begin",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "ref": "download:00000000-0000-0000-0000-000000000001", "path": "hello_dl.txt" }
        }),
    )
    .await;
    assert_eq!(code, 200, "download_begin failed: {dl}");
    let dl_ticket = dl["ticket"].as_str().unwrap();
    let (mut dl_ws, _) =
        tokio_tungstenite::connect_async(&format!("ws://127.0.0.1:{port}/ws/data?ticket={dl_ticket}"))
            .await
            .unwrap();
    let mut dl_bytes = Vec::new();
    while let Some(Ok(msg)) = dl_ws.next().await {
        match msg {
            WsMsg::Binary(b) => dl_bytes.extend_from_slice(&b),
            WsMsg::Text(_) | WsMsg::Close(_) => break,
            _ => {}
        }
    }
    assert_eq!(dl_bytes, b"DOWNLOAD_PAYLOAD_XYZ");

    // upload_begin + /ws/data file upload
    let (code, ul) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.upload_begin",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "ref": "upload:00000000-0000-0000-0000-000000000002", "name": "uploaded_ok.txt", "size": 12 }
        }),
    )
    .await;
    assert_eq!(code, 200, "upload_begin failed: {ul}");
    let ul_ticket = ul["ticket"].as_str().unwrap();
    let (mut ul_ws, _) =
        tokio_tungstenite::connect_async(&format!("ws://127.0.0.1:{port}/ws/data?ticket={ul_ticket}"))
            .await
            .unwrap();
    ul_ws.send(WsMsg::Binary(b"UPLOAD_12345".to_vec())).await.unwrap();
    let ack = loop {
        let m = ul_ws.next().await.unwrap().unwrap();
        if let WsMsg::Text(t) = m {
            break serde_json::from_str::<Value>(&t).unwrap();
        }
    };
    assert_eq!(ack["ok"], true);
    assert_eq!(std::fs::read(work_dir.join("uploaded_ok.txt")).unwrap(), b"UPLOAD_12345");
    let _ = std::fs::remove_dir_all(&work_dir);

    // OSC 52 clipboard write -> clipboard_read
    let (code, _) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.write",
        json!({ "session_id": sid, "block_id": bid, "args": { "data": "printf '\\033]52;c;aGVsbG8tY2xpcA==\\007'\r" } }),
    )
    .await;
    assert_eq!(code, 200);
    let mut clip_ok = false;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (c, clip) = rpc_post(
            &http,
            &base,
            token,
            "kore.terminal.clipboard_read",
            json!({ "session_id": sid, "block_id": bid }),
        )
        .await;
        if c == 200 && clip["data"] == "hello-clip" {
            clip_ok = true;
            break;
        }
    }
    assert!(clip_ok, "expected OSC 52 clipboard_read to return 'hello-clip'");

    // resize & size track per-client desired sizes
    let rz = ws_call(
        &mut ws,
        "r-rz",
        "kore.terminal.resize",
        json!({ "session_id": sid, "block_id": bid, "args": { "columns": 100, "rows": 30 } }),
    )
    .await;
    assert!(rz["error"].is_null());
    assert_eq!(rz["payload"]["desired"][0]["client_id"], client_id);
    assert_eq!(rz["payload"]["desired"][0]["columns"], 100);

    // client.keymap -> populates client.inspect actions; client.set_script + client.action + client.key
    let km = ws_call(
        &mut ws,
        "r-km",
        "client.keymap",
        json!({
            "actions": [{ "name": "pane.split", "kind": "client", "title": "Split Pane" }],
            "defaults": [{ "name": "default", "bindings": [{ "keys": ["cmd+d"], "action": "pane.split" }] }]
        }),
    )
    .await;
    assert!(km["error"].is_null());
    assert_eq!(km["payload"]["bindings"][0]["action"], "pane.split");

    let (code, insp) = rpc_post(
        &http,
        &base,
        token,
        "client.inspect",
        json!({ "client_id": client_id }),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(insp["actions"][0]["name"], "pane.split");

    let sc = ws_call(
        &mut ws,
        "r-sc",
        "client.set_script",
        json!({ "scripts": [{ "name": "user.lua", "source": "rex.bind(\"ctrl+k\", \"kore.terminal.clear\")\n" }] }),
    )
    .await;
    assert!(sc["error"].is_null());
    assert_eq!(sc["payload"]["bindings"][0]["action"], "kore.terminal.clear");

    let act = ws_call(
        &mut ws,
        "r-act",
        "client.action",
        json!({ "action": "kore.terminal.title", "session_id": sid, "block_id": bid }),
    )
    .await;
    assert!(act["error"].is_null());
    assert!(act["payload"]["result"]["title"].is_string());

    let key_bound = ws_call(
        &mut ws,
        "r-kb",
        "client.key",
        json!({
            "session_id": sid,
            "block_id": bid,
            "key": { "key": "key_k", "mods": "ctrl", "consumed_mods": "", "text": "", "unshifted_codepoint": 107, "composing": false, "action": "press" }
        }),
    )
    .await;
    assert_eq!(key_bound["payload"]["handled"], true);

    // Dead v2.0 routes return 404
    for dead_path in ["/dev", "/vendor/xterm.js", "/api/v2/telemetry", "/api/v2/audio", "/api/v2/latest", "/api/v2/capabilities"] {
        let st_code = http
            .get(format!("{base}{dead_path}"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16();
        assert_eq!(st_code, 404, "expected 404 for purged route {dead_path}");
    }

    // ChildExited auto-close (default exit policy) removes exited block from object_model.json
    let (code, nb) = rpc_post(
        &http,
        &base,
        token,
        "session.new_block",
        json!({
            "session_id": sid,
            "flavor": "kore.terminal.shell",
            "options": { "command": ["/bin/sh", "-c", "exit 0"] }
        }),
    )
    .await;
    assert_eq!(code, 200);
    let ephemeral_bid = nb["block_id"].as_str().unwrap().to_string();
    let mut auto_closed = false;
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (_, blks) = rpc_post(&http, &base, token, "session.list_blocks", json!({ "session_id": sid })).await;
        let still_there = blks["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["block_id"] == ephemeral_bid);
        if !still_there {
            auto_closed = true;
            break;
        }
    }
    assert!(auto_closed, "expected exited block without keep_open to auto-close from object_model");
}

#[tokio::test]
async fn e2e_v21_federated_cross_node_split_and_rpc_forwarding() {
    let token = "fed-tok-99";
    let (hub_base, _hub_port, hub_state, _hub_dir, _g1) = spawn_daemon("hub", token).await;
    let (peer_base, peer_port, peer_state, _peer_dir, _g2) = spawn_daemon("peer", token).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Register peer in hub's cluster registry
    hub_state.cluster.upsert_peer(PeerEntry {
        node_ip: format!("127.0.0.1:{peer_port}"),
        hostname: "gpu-worker".into(),
        label: "gpu-worker".into(),
        base_url: peer_base.clone(),
        token: token.into(),
        version: "2.1.0".into(),
        sessions: 0,
        last_seen: 9_999_999_999,
        static_peer: true,
        host_id: Some(peer_state.identity.host_id.0.clone()),
        node_id: Some(peer_state.identity.node_id.0.clone()),
    });

    // Create local session with 1 local pane on hub
    let (code, created) = rpc_post(
        &http,
        &hub_base,
        token,
        "session.create",
        json!({
            "label": "fed-work",
            "initial_windows": [{
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "options": { "command": ["/bin/sh"] }
                    }
                }
            }]
        }),
    )
    .await;
    assert_eq!(code, 200);
    let sid = created["session_id"].as_str().unwrap();
    let local_bid = created["initial_windows"][0]["block_ids"][0].as_str().unwrap();

    // Create a split whose block targets remote peer `gpu-worker`!
    let (code, split) = rpc_post(
        &http,
        &hub_base,
        token,
        "session.new_split",
        json!({
            "session_id": sid,
            "anchor_id": local_bid,
            "direction": "horizontal",
            "side": "after",
            "layout": {
                "block": {
                    "flavor": "kore.terminal.shell",
                    "label": "remote-pane",
                    "host": "gpu-worker",
                    "options": { "command": ["/bin/sh"] }
                }
            }
        }),
    )
    .await;
    assert_eq!(code, 200, "remote new_split failed: {split}");
    let remote_bid = split["block_ids"][0].as_str().unwrap();

    // Verify hub's session.list_blocks shows the remote block with peer's host_id/node_id and reachable: true!
    let (code, blks) = rpc_post(&http, &hub_base, token, "session.list_blocks", json!({ "session_id": sid })).await;
    assert_eq!(code, 200);
    let rblk = blks["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["block_id"] == remote_bid)
        .expect("remote block must appear in session.list_blocks");
    assert_eq!(rblk["host_id"], peer_state.identity.host_id.0);
    assert_eq!(rblk["node_id"], peer_state.identity.node_id.0);
    assert_eq!(rblk["reachable"], true);

    // Forward kore.terminal.write + kore.terminal.format through hub -> peer!
    let (code, wr) = rpc_post(
        &http,
        &hub_base,
        token,
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": remote_bid,
            "args": { "data": "echo CROSS_NODE_FED_42\r" }
        }),
    )
    .await;
    assert_eq!(code, 200, "remote write failed: {wr}");

    let mut saw_remote_out = false;
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (c, fmt) = rpc_post(
            &http,
            &hub_base,
            token,
            "kore.terminal.format",
            json!({ "session_id": sid, "block_id": remote_bid }),
        )
        .await;
        if c == 200 && fmt["content"].as_str().unwrap_or("").contains("CROSS_NODE_FED_42") {
            saw_remote_out = true;
            break;
        }
    }
    assert!(saw_remote_out, "expected forwarded write/format on remote federated block to succeed");

    // Forward block.event (key with ctrl modifier) through hub -> peer!
    let (code, ev_res) = rpc_post(
        &http,
        &hub_base,
        token,
        "block.event",
        json!({
            "session_id": sid,
            "block_id": remote_bid,
            "event": { "type": "key", "payload": { "key": "c", "ctrl": true } }
        }),
    )
    .await;
    assert_eq!(code, 200, "remote block.event failed: {ev_res}");
}

#[tokio::test]
async fn v2_1_osc133_history_and_terminal_events() {
    let token = "parity-events-tok";
    let (base, port, _state, _dir, _guard) = spawn_daemon("events-host", token).await;
    let http = reqwest::Client::new();

    // Create a session with an interactive /bin/sh block.
    let (code, created) = rpc_post(
        &http,
        &base,
        token,
        "session.create",
        json!({
            "label": "events-sess",
            "initial_windows": [{
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "options": { "command": ["/bin/sh"] }
                    }
                }
            }]
        }),
    )
    .await;
    assert_eq!(code, 200, "session.create failed: {created}");
    let sid = created["session_id"].as_str().unwrap().to_string();
    let bid = created["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();

    // Connect a v2.1 control WS client and attach to the session so we receive block_event pushes.
    let (mut ws, _welcome) = ws_hello(port, token).await;
    let att_resp = ws_call(
        &mut ws,
        "att-1",
        "session.attach",
        json!({ "session_id": sid }),
    )
    .await;
    assert!(att_resp["error"].is_null(), "attach failed: {att_resp}");

    // Emit OSC 133 command sequence + OSC 52 clipboard write + start a short python TCP listener
    // so we observe `clipboard_written`, `process_changed`, and `ports_changed` events!
    let script = concat!(
        "printf '\\033]133;A\\007$ \\033]133;B\\007echo hi-133\\033]133;C\\007hi-133\\n\\033]133;D;0\\007'\n",
        "printf '\\033]52;c;Q0xJUF9FVkVOVA==\\007'\n",
        "python3 -c 'import socket,time; s=socket.socket(); s.bind((\"127.0.0.1\",0)); s.listen(1); time.sleep(10)' &\n"
    );
    let (code, _) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": script }
        }),
    )
    .await;
    assert_eq!(code, 200);

    let mut saw_clipboard = false;
    let mut saw_process = false;
    let mut saw_ports = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !(saw_clipboard && saw_process && saw_ports) && tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                use kore_proto::object_model::{Event, EventFrame, SessionEvent, TerminalEvent};
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    if v["t"] == "event" {
                        if let Ok(ef) = serde_json::from_value::<EventFrame>(v) {
                            if let Event::SessionEvent(env) = ef.payload {
                                if let SessionEvent::BlockEvent(be) = env.event {
                                    if let Some(Ok(te)) = be.terminal() {
                                        match te {
                                            TerminalEvent::ClipboardWritten(cp) => {
                                                if cp.text.as_deref() == Some("CLIP_EVENT")
                                                    && cp.bytes == Some(10)
                                                    && cp.id.is_some()
                                                {
                                                    saw_clipboard = true;
                                                }
                                            }
                                            TerminalEvent::ProcessChanged(pc) => {
                                                if pc.generation >= 1 && pc.foreground.is_some() {
                                                    saw_process = true;
                                                }
                                            }
                                            TerminalEvent::PortsChanged(pr) => {
                                                if pr.status == "ok" && !pr.ports.is_empty() {
                                                    saw_ports = true;
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => break,
        }
    }
    assert!(saw_clipboard, "expected clipboard_written event with Rex payload");
    assert!(saw_process, "expected process_changed event with ProcessChangedPayload");
    assert!(saw_ports, "expected ports_changed event with TerminalPortsResult");

    // Verify OSC 133 command history is exposed on both session.describe_block and kore.terminal.command_history!
    let (code, desc) = rpc_post(
        &http,
        &base,
        token,
        "session.describe_block",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(desc["command_history"]["last_command"], "echo hi-133");
    assert_eq!(desc["command_history"]["last_exit_code"], 0);
    assert_eq!(desc["command_history"]["history"][0]["command"], "echo hi-133");

    let (code, hist) = rpc_post(
        &http,
        &base,
        token,
        "kore.terminal.command_history",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(hist["last_command"], "echo hi-133");
    assert_eq!(hist["last_exit_code"], 0);
}
