//! End-to-end tests for the `block.wait` control method (Kore 0.8.8 semantic
//! terminal v2): event-driven waits for OSC 133 prompt / command-finish
//! transitions, timeout handling, single WS response frame, and the extended
//! `command_history` block method (`commands[]` records with trust metadata).

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_daemon::boot::boot_v2_1;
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
        "kw-{tag}-{}",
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

/// Keep spawned test shells from inheriting a live daemon's connection env.
fn clear_kore_env() {
    for key in ["KORE_SERVER", "KORE_TOKEN", "KORE_RUNTIME_DIR"] {
        std::env::remove_var(key);
    }
}

async fn spawn_daemon(tag: &str, token: &str) -> (String, u16, DaemonState, PathBuf, common::TestRuntimeGuard) {
    clear_kore_env();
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

async fn ws_hello(port: u16, token: &str) -> WsStream {
    let url = format!("ws://127.0.0.1:{port}/ws?token={token}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let hello = json!({
        "t": "hello",
        "api_revision": KORE_API_REVISION,
        "api_min_revision": KORE_API_MIN_REVISION,
        "client": { "kind": "app", "platform": "linux", "name": "KoreWaitTest", "version": "0.8.8" },
        "features": []
    });
    ws.send(WsMsg::Text(hello.to_string())).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        let msg = tokio::time::timeout(rem, ws.next())
            .await
            .expect("timed out waiting for welcome")
            .unwrap()
            .unwrap();
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            assert_eq!(v["t"], "welcome", "expected welcome: {v}");
            return ws;
        }
    }
}

async fn ws_call(ws: &mut WsStream, id: &str, method: &str, payload: Value) -> Value {
    let req = json!({ "t": "request", "id": id, "method": method, "payload": payload });
    ws.send(WsMsg::Text(req.to_string())).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        let msg = tokio::time::timeout(rem, ws.next())
            .await
            .expect("timed out waiting for ws response")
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

fn block_wait_payload(session_id: &str, block_id: &str, until: &str, timeout_ms: u64) -> Value {
    json!({
        "session_id": session_id,
        "block_id": block_id,
        "until": until,
        "timeout_ms": timeout_ms,
    })
}

#[tokio::test]
async fn e2e_block_wait_semantic_transitions_timeout_and_history() {
    let token = "wait-tok-1";
    let (base, port, state, dir, _guard) = spawn_daemon("main", token).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let (code, created) = rpc_post(
        &http,
        &base,
        token,
        "session.create",
        json!({
            "label": "wait",
            "initial_windows": [{
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "options": {
                            "cwd": dir.to_string_lossy(),
                            "command": ["/bin/sh"],
                            "exit": "keep_open"
                        }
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

    // (c) Short timeout on a block that has not emitted any OSC 133 prompt yet.
    let t0 = Instant::now();
    let (code, timeout_body) = rpc_post(
        &http,
        &base,
        token,
        "block.wait",
        block_wait_payload(&sid, &bid, "prompt", 150),
    )
    .await;
    assert_eq!(code, 504, "expected HTTP timeout status: {timeout_body}");
    assert_eq!(timeout_body["error"]["code"], "timeout");
    assert_eq!(timeout_body["error"]["message"], "wait timed out after 150ms");
    assert!(
        t0.elapsed() >= Duration::from_millis(130),
        "timeout returned too early: {:?}",
        t0.elapsed()
    );

    // Unknown request fields are rejected (deny_unknown_fields).
    let (code, bad_body) = rpc_post(
        &http,
        &base,
        token,
        "block.wait",
        json!({
            "session_id": sid, "block_id": bid, "until": "prompt", "timeout_ms": 100, "bogus": true
        }),
    )
    .await;
    assert_eq!(code, 400, "unknown field should be bad_request: {bad_body}");
    assert_eq!(bad_body["error"]["code"], "bad_request");

    // (a) Event-driven `command_finished`: the wait is in flight before the
    // OSC 133 A/B/<cmd>/C/output/D;7/A sequence is printed by the shell.
    let wait_http = http.clone();
    let wait_base = base.clone();
    let wait_token = token.to_string();
    let wait_sid = sid.clone();
    let wait_bid = bid.clone();
    let wait_fut = async move {
        rpc_post(
            &wait_http,
            &wait_base,
            &wait_token,
            "block.wait",
            block_wait_payload(&wait_sid, &wait_bid, "command_finished", 5000),
        )
        .await
    };
    let pty = state.pty.clone();
    let drive_bid = bid.clone();
    let drive_fut = async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        pty.write_input(
            &drive_bid,
            Bytes::from_static(
                b"printf '\\033]133;A\\007$ \\033]133;B\\007false\\033]133;C\\007boom\\n\\033]133;D;7\\007\\033]133;A\\007$ '\n",
            ),
        )
        .unwrap();
    };
    let ((code, body), _) = tokio::join!(wait_fut, drive_fut);
    assert_eq!(code, 200, "block.wait command_finished failed: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["event"], "command_finished");
    assert_eq!(body["block_id"], bid);
    assert_eq!(body["command"], "false");
    assert_eq!(body["exit_code"], 7);
    assert_eq!(body["index"], 0);
    assert!(body["duration_ms"].is_u64(), "duration_ms missing: {body}");
    assert_eq!(body["untrusted"], true);
    assert_eq!(body["trust"], "untrusted_terminal_output");
    assert!(
        body["waited_ms"].as_u64().unwrap() >= 100,
        "expected event-driven wait (not immediate): {body}"
    );

    // (b) Already prompt-ready: the trailing 133;A made a fresh prompt, so
    // `until=prompt` returns immediately with waited_ms 0.
    let (code, body) = rpc_post(
        &http,
        &base,
        token,
        "block.wait",
        block_wait_payload(&sid, &bid, "prompt", 2000),
    )
    .await;
    assert_eq!(code, 200, "immediate prompt wait failed: {body}");
    assert_eq!(body["event"], "prompt_ready");
    assert_eq!(body["waited_ms"], 0);
    assert_eq!(body["untrusted"], true);
    assert_eq!(body["trust"], "untrusted_terminal_output");

    // (b) Event-driven `prompt`: start a running command (133;B/<cmd>/133;C,
    // no D), then wait and deliver 133;A to finalize it and mark the prompt.
    state
        .pty
        .write_input(
            &bid,
            Bytes::from_static(b"printf '\\033]133;B\\007running-cmd\\033]133;C\\007working\\n'\n"),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snap = state.pty.command_history(&bid).unwrap_or_default();
        if snap.running_command.is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "running command not observed in tracker: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let wait_http = http.clone();
    let wait_base = base.clone();
    let wait_token = token.to_string();
    let wait_sid = sid.clone();
    let wait_bid = bid.clone();
    let wait_fut = async move {
        rpc_post(
            &wait_http,
            &wait_base,
            &wait_token,
            "block.wait",
            block_wait_payload(&wait_sid, &wait_bid, "prompt", 5000),
        )
        .await
    };
    let pty = state.pty.clone();
    let drive_bid = bid.clone();
    let drive_fut = async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        pty.write_input(&drive_bid, Bytes::from_static(b"printf '\\033]133;A\\007$ '\n"))
            .unwrap();
    };
    let ((code, body), _) = tokio::join!(wait_fut, drive_fut);
    assert_eq!(code, 200, "block.wait prompt failed: {body}");
    assert_eq!(body["event"], "prompt_ready");
    assert_eq!(body["block_id"], bid);
    assert_eq!(body["untrusted"], true);
    assert_eq!(body["trust"], "untrusted_terminal_output");
    assert!(
        body["waited_ms"].as_u64().unwrap() >= 100,
        "expected event-driven prompt wait: {body}"
    );

    // (e) `command_history` via `block.method` exposes the `commands[]`
    // records with untrusted-terminal-output provenance.
    let (code, hist) = rpc_post(
        &http,
        &base,
        token,
        "block.method",
        json!({ "session_id": sid, "block_id": bid, "method": "command_history" }),
    )
    .await;
    assert_eq!(code, 200, "command_history failed: {hist}");
    let commands = hist["commands"]
        .as_array()
        .expect("command_history.commands[] must be present");
    assert!(commands.len() >= 2, "expected >=2 records: {hist}");
    assert_eq!(commands[0]["command"], "false");
    assert_eq!(commands[0]["exit_code"], 7);
    assert_eq!(commands[0]["index"], 0);
    assert_eq!(commands[0]["running"], false);
    assert_eq!(commands[0]["untrusted"], true);
    assert_eq!(commands[0]["trust"], "untrusted_terminal_output");
    assert_eq!(commands[1]["command"], "running-cmd");
    assert_eq!(commands[1]["index"], 1);
    assert_eq!(commands[1]["running"], false);
    assert_eq!(commands[1]["untrusted"], true);
    assert_eq!(commands[1]["trust"], "untrusted_terminal_output");

    // (d) Over WS, a `block.wait` request yields exactly one response frame.
    let mut ws = ws_hello(port, token).await;
    let att = ws_call(&mut ws, "att-1", "session.attach", json!({ "session_id": sid })).await;
    assert!(
        att.get("error").is_none() || att["error"].is_null(),
        "session.attach failed: {att}"
    );
    ws.send(WsMsg::Text(
        json!({
            "t": "request",
            "id": "wait-ws-1",
            "method": "block.wait",
            "payload": block_wait_payload(&sid, &bid, "command_finished", 5000),
        })
        .to_string(),
    ))
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(150)).await;
    state
        .pty
        .write_input(
            &bid,
            Bytes::from_static(
                b"printf '\\033]133;A\\007$ \\033]133;B\\007ws-cmd\\033]133;C\\007ws-out\\n\\033]133;D;0\\007\\033]133;A\\007$ '\n",
            ),
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut responses: Vec<Value> = Vec::new();
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(rem, ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["t"] == "response" && v["id"] == "wait-ws-1" {
                    responses.push(v);
                    break;
                }
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(e))) => panic!("ws error waiting for block.wait response: {e}"),
            Ok(None) => panic!("ws closed before block.wait response"),
            Err(_) => break,
        }
    }
    assert_eq!(responses.len(), 1, "expected one response frame: {responses:?}");
    let resp = &responses[0];
    assert!(
        resp.get("error").is_none() || resp["error"].is_null(),
        "WS block.wait returned error: {resp}"
    );
    let body = &resp["payload"];
    assert_eq!(body["ok"], true);
    assert_eq!(body["event"], "command_finished");
    assert_eq!(body["block_id"], bid);
    assert_eq!(body["command"], "ws-cmd");
    assert_eq!(body["exit_code"], 0);
    assert_eq!(body["index"], 2);
    assert_eq!(body["untrusted"], true);
    assert_eq!(body["trust"], "untrusted_terminal_output");

    // Drain briefly to prove no duplicate response frame for this request.
    let quiet_deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < quiet_deadline {
        let rem = quiet_deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(rem, ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(t)))) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                assert!(
                    !(v["t"] == "response" && v["id"] == "wait-ws-1"),
                    "duplicate response frame for wait-ws-1: {v}"
                );
            }
            Ok(Some(Ok(_))) => {}
            _ => break,
        }
    }

    // Exit wait: event-driven on BlockExited, then immediate once exited.
    let wait_http = http.clone();
    let wait_base = base.clone();
    let wait_token = token.to_string();
    let wait_sid = sid.clone();
    let wait_bid = bid.clone();
    let wait_fut = async move {
        rpc_post(
            &wait_http,
            &wait_base,
            &wait_token,
            "block.wait",
            block_wait_payload(&wait_sid, &wait_bid, "exit", 5000),
        )
        .await
    };
    let pty = state.pty.clone();
    let drive_bid = bid.clone();
    let drive_fut = async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        pty.write_input(&drive_bid, Bytes::from_static(b"exit 3\n"))
            .unwrap();
    };
    let ((code, body), _) = tokio::join!(wait_fut, drive_fut);
    assert_eq!(code, 200, "block.wait exit failed: {body}");
    assert_eq!(body["event"], "exited");
    assert_eq!(body["block_id"], bid);
    assert_eq!(body["exit_code"], 3);
    assert_eq!(body["untrusted"], true);
    assert_eq!(body["trust"], "untrusted_terminal_output");
    assert!(
        body["waited_ms"].as_u64().unwrap() >= 100,
        "expected event-driven exit wait: {body}"
    );

    let (code, body) = rpc_post(
        &http,
        &base,
        token,
        "block.wait",
        block_wait_payload(&sid, &bid, "exit", 500),
    )
    .await;
    assert_eq!(code, 200, "immediate exit wait failed: {body}");
    assert_eq!(body["event"], "exited");
    assert_eq!(body["exit_code"], 3);
    assert_eq!(body["waited_ms"], 0);
}
