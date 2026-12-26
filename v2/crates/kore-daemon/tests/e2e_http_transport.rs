//! Kore v0.8.3 E2E: HTTP fallback transport (`/api/v2/transport/*`).
//!
//! Covers:
//! - `open(hello)` -> `poll` receives `welcome`
//! - `send` control RPC -> `poll` receives `response`
//! - binary `FTYPE_PING_PONG` frame round-trips through base64 JSON framing
//! - wrong token -> 401; unknown `sid` / wrong principal -> 404
//! - invalid hello / send payloads -> 400
//! - `close` tears down the session and removes it from the registry

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::body::{to_bytes, Body};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use kore_daemon::boot::boot_v2_1;
use kore_daemon::server::{build_router, DaemonState};
use kore_daemon::ws::{pack_frame, unpack_frame, FTYPE_PING_PONG};
use kore_proto::pairing::PairClaimRequest;
use serde_json::{json, Value};
use tower::ServiceExt as _;
use uuid::Uuid;

fn tmp_root(tag: &str) -> PathBuf {
    let dir = PathBuf::from("/tmp").join(format!(
        "kore-transport-{tag}-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn send_req(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let raw = to_bytes(resp.into_body(), 8 * 1024 * 1024).await.unwrap();
    let val: Value = serde_json::from_slice(&raw).unwrap_or_else(|e| {
        panic!(
            "{method} {uri} non-JSON ({status}): {e}; raw={}",
            String::from_utf8_lossy(&raw)
        )
    });
    (status, headers, val)
}

async fn send_raw(
    app: &Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = builder
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let raw = to_bytes(resp.into_body(), 8 * 1024 * 1024).await.unwrap();
    let val: Value = serde_json::from_slice(&raw).unwrap_or_else(|e| {
        panic!(
            "{method} {uri} non-JSON ({status}): {e}; raw={}",
            String::from_utf8_lossy(&raw)
        )
    });
    (status, val)
}

fn hello_frame() -> Value {
    json!({
        "t": "hello",
        "api_revision": 1,
        "api_min_revision": 1,
        "features": [],
        "client": {
            "kind": "app",
            "platform": "web",
            "instance_id": "http-transport-test",
        },
    })
}

async fn poll_frames(
    app: &Router,
    tok: &str,
    sid: &str,
    wait_ms: u64,
) -> (StatusCode, HeaderMap, Value) {
    send_req(
        app,
        "GET",
        &format!("/api/v2/transport/poll?sid={sid}&wait_ms={wait_ms}"),
        Some(tok),
        None,
    )
    .await
}

/// Poll until a frame matching `pred` arrives (collecting all frames seen).
async fn poll_until<F>(app: &Router, tok: &str, sid: &str, pred: F) -> (Value, HeaderMap)
where
    F: Fn(&Value) -> bool,
{
    let mut seen: Vec<Value> = Vec::new();
    for _ in 0..10 {
        let (sc, headers, v) = poll_frames(app, tok, sid, 3000).await;
        assert_eq!(sc, StatusCode::OK, "poll failed: {v}");
        if let Some(arr) = v["frames"].as_array() {
            for f in arr {
                seen.push(f.clone());
                if pred(f) {
                    return (f.clone(), headers);
                }
            }
        }
        if v["closed"] == true {
            break;
        }
    }
    panic!("expected frame not received; seen={seen:?}");
}

async fn setup(tag: &str) -> (DaemonState, Router, String, common::TestRuntimeGuard) {
    let root = tmp_root(tag);
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");
    let boot = boot_v2_1(&rt, Some(&cfg), format!("transport-{tag}"), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(boot.pty.clone());
    let tok = format!("transport-{tag}-master-token");
    let st = DaemonState::new(
        format!("transport-{tag}"),
        format!("Transport {tag}"),
        format!("transport-{tag}"),
        "127.0.0.1".into(),
        8198,
        tok.clone(),
        None,
        None,
        boot.pty.clone(),
        &rt,
    )
    .with_v2_1(boot.identity.clone(), boot.model_store.clone());
    let app = build_router(st.clone());
    (st, app, tok, guard)
}

#[tokio::test]
async fn e2e_http_transport_open_poll_send_binary_close() {
    let (st, app, tok, _guard) = setup("roundtrip").await;

    // --- Wrong token -> 401 ---
    let (sc, _, _) = send_req(
        &app,
        "POST",
        "/api/v2/transport/open",
        Some("wrong-token"),
        Some(hello_frame()),
    )
    .await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);
    let (sc, _, _) = send_req(
        &app,
        "POST",
        "/api/v2/transport/open",
        None,
        Some(hello_frame()),
    )
    .await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);

    // --- Invalid hello bodies -> 400 ---
    let (sc, _, v) = send_req(
        &app,
        "POST",
        "/api/v2/transport/open",
        Some(&tok),
        Some(json!({ "t": "ping", "ts": 1 })),
    )
    .await;
    assert_eq!(sc, StatusCode::BAD_REQUEST, "non-hello must be 400: {v}");
    assert_eq!(v["code"], "bad_request");
    let (sc, _, _) = send_req(
        &app,
        "POST",
        "/api/v2/transport/open",
        Some(&tok),
        Some(json!([1, 2, 3])),
    )
    .await;
    assert_eq!(sc, StatusCode::BAD_REQUEST);
    let big_hello = format!("{{\"t\":\"hello\",\"pad\":\"{}\"}}", "x".repeat(70 * 1024));
    let (sc, v) = send_raw(
        &app,
        "POST",
        "/api/v2/transport/open",
        Some(&tok),
        big_hello.into_bytes(),
    )
    .await;
    assert_eq!(sc, StatusCode::BAD_REQUEST, "oversized hello must be 400: {v}");

    // --- open(hello) ---
    let (sc, _, v) = send_req(
        &app,
        "POST",
        "/api/v2/transport/open",
        Some(&tok),
        Some(hello_frame()),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "open failed: {v}");
    assert_eq!(v["ok"], true);
    let sid = v["sid"].as_str().expect("sid").to_string();
    assert_eq!(sid.len(), 32, "sid must be 32 hex chars: {sid}");
    assert!(sid.chars().all(|c| c.is_ascii_hexdigit()));

    // --- poll gets welcome ---
    let (welcome, headers) = poll_until(&app, &tok, &sid, |f| {
        f["t"] == "text"
            && serde_json::from_str::<Value>(f["d"].as_str().unwrap_or("{}"))
                .map(|d| d["t"] == "welcome")
                .unwrap_or(false)
    })
    .await;
    let welcome_json: Value = serde_json::from_str(welcome["d"].as_str().unwrap()).unwrap();
    assert_eq!(welcome_json["t"], "welcome");
    assert_eq!(
        headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store"),
        "poll must set Cache-Control: no-store"
    );

    // --- send control RPC -> poll gets response ---
    let req_text = json!({ "t": "request", "id": "req-1", "method": "server.whoami" }).to_string();
    let (sc, _, v) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        Some(&tok),
        Some(json!({ "frames": [{ "t": "text", "d": req_text }] })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "send failed: {v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["accepted"], 1);

    let (resp, _) = poll_until(&app, &tok, &sid, |f| {
        f["t"] == "text"
            && serde_json::from_str::<Value>(f["d"].as_str().unwrap_or("{}"))
                .map(|d| d["t"] == "response" && d["id"] == "req-1")
                .unwrap_or(false)
    })
    .await;
    let resp_json: Value = serde_json::from_str(resp["d"].as_str().unwrap()).unwrap();
    assert_eq!(resp_json["t"], "response");
    assert_eq!(resp_json["id"], "req-1");
    assert_eq!(resp_json["payload"]["principal"]["kind"], "token");

    // --- binary PING/PONG frame round-trips ---
    let ping = pack_frame(FTYPE_PING_PONG, 7, 42, b"hello-bin");
    let (sc, _, v) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        Some(&tok),
        Some(json!({ "frames": [{ "t": "bin", "d": B64.encode(&ping) }] })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "send binary failed: {v}");
    assert_eq!(v["accepted"], 1);
    let (bin_frame, _) = poll_until(&app, &tok, &sid, |f| f["t"] == "bin").await;
    let raw = B64.decode(bin_frame["d"].as_str().unwrap()).unwrap();
    let (ftype, sub_id, seq, payload) = unpack_frame(&raw).expect("valid !BBHQ frame");
    assert_eq!(ftype, FTYPE_PING_PONG);
    assert_eq!(sub_id, 7);
    assert_eq!(seq, 42);
    assert_eq!(payload, b"hello-bin");

    // --- invalid send payloads -> 400 ---
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        Some(&tok),
        Some(json!({ "frames": [{ "t": "bin", "d": "!!!not-base64!!!" }] })),
    )
    .await;
    assert_eq!(sc, StatusCode::BAD_REQUEST);
    let too_many: Vec<Value> = (0..513)
        .map(|_| json!({ "t": "text", "d": "{}" }))
        .collect();
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        Some(&tok),
        Some(json!({ "frames": too_many })),
    )
    .await;
    assert_eq!(sc, StatusCode::BAD_REQUEST);
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        Some(&tok),
        Some(json!({ "frames": "nope" })),
    )
    .await;
    assert_eq!(sc, StatusCode::BAD_REQUEST);

    // --- unknown sid -> 404 ---
    let (sc, _, _) = poll_frames(&app, &tok, "deadbeefdeadbeefdeadbeefdeadbeef", 100).await;
    assert_eq!(sc, StatusCode::NOT_FOUND);
    let (sc, _, _) = send_req(
        &app,
        "POST",
        "/api/v2/transport/send?sid=deadbeefdeadbeefdeadbeefdeadbeef",
        Some(&tok),
        Some(json!({ "frames": [] })),
    )
    .await;
    assert_eq!(sc, StatusCode::NOT_FOUND);

    // --- wrong principal -> 404 ---
    let pair = st
        .pairing
        .create_session(
            "transport-roundtrip",
            "paired-client",
            vec![],
            None,
            None,
            300,
            vec![],
        );
    let claimed = st
        .pairing
        .claim(
            "transport-test-key",
            &PairClaimRequest {
                code: pair.code.clone(),
                device_name: Some("transport-test".into()),
                client_kind: Some("web".into()),
            },
            "transport-roundtrip",
            "Transport roundtrip",
            vec![],
            None,
        )
        .expect("pair claim");
    let other_tok = claimed.token;
    let (sc, _, v) = poll_frames(&app, &other_tok, &sid, 100).await;
    assert_eq!(sc, StatusCode::NOT_FOUND, "wrong principal poll: {v}");
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        Some(&other_tok),
        Some(json!({ "frames": [] })),
    )
    .await;
    assert_eq!(sc, StatusCode::NOT_FOUND);
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/close?sid={sid}"),
        Some(&other_tok),
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::NOT_FOUND);

    // --- close removes the session ---
    let (sc, _, v) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/close?sid={sid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "close failed: {v}");
    assert_eq!(v["ok"], true);
    assert_eq!(st.http_transports.len(), 0, "close must remove session");
    let (sc, _, _) = poll_frames(&app, &tok, &sid, 100).await;
    assert_eq!(sc, StatusCode::NOT_FOUND);
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        Some(&tok),
        Some(json!({ "frames": [] })),
    )
    .await;
    assert_eq!(sc, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn e2e_http_transport_poll_timeout_and_auth_required() {
    let (_st, app, tok, _guard) = setup("timeout").await;

    let (sc, _, v) = send_req(
        &app,
        "POST",
        "/api/v2/transport/open",
        Some(&tok),
        Some(hello_frame()),
    )
    .await;
    assert_eq!(sc, StatusCode::OK);
    let sid = v["sid"].as_str().unwrap().to_string();

    // Drain the welcome frame.
    let (_welcome, _) = poll_until(&app, &tok, &sid, |f| {
        f["t"] == "text"
            && serde_json::from_str::<Value>(f["d"].as_str().unwrap_or("{}"))
                .map(|d| d["t"] == "welcome")
                .unwrap_or(false)
    })
    .await;

    // Auth required on every transport endpoint.
    let (sc, _, _) = send_req(
        &app,
        "GET",
        &format!("/api/v2/transport/poll?sid={sid}&wait_ms=0"),
        None,
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/send?sid={sid}"),
        None,
        Some(json!({ "frames": [] })),
    )
    .await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);
    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/close?sid={sid}"),
        None,
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);

    // `wait_ms=0` on an empty queue returns immediately with empty frames.
    let (sc, headers, v) = poll_frames(&app, &tok, &sid, 0).await;
    assert_eq!(sc, StatusCode::OK, "poll timeout failed: {v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["frames"].as_array().map(|a| a.len()), Some(0));
    assert_eq!(v["closed"], false);
    assert_eq!(v["more"], false);
    assert_eq!(
        headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("no-store")
    );

    let (sc, _, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/transport/close?sid={sid}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::OK);
}
