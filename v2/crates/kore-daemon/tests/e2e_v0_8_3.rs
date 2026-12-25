//! Kore v0.8.3 E2E: polymorphic panel telemetry + closed-loop `verify`.
//!
//! Covers:
//! - `POST/GET /api/v2/blocks/:id/telemetry` (sanitized bounded ingest + read-back)
//! - `POST /api/v2/blocks/:id/verify` for browser panels: 2xx HTML non-empty passes,
//!   404 fails, blank HTML body fails, client telemetry errors fail
//! - `POST /api/v2/blocks/:id/verify` for file panels: existing file passes, missing fails
//! - Auth gate: unauthenticated TCP callers get 401

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use kore_daemon::boot::boot_v2_1;
use kore_daemon::server::{build_router, DaemonState};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tower::ServiceExt as _;
use uuid::Uuid;

fn tmp_root(tag: &str) -> PathBuf {
    let dir = PathBuf::from("/tmp").join(format!(
        "kore-083-{tag}-{}",
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn send_req(
    app: &axum::Router,
    method: &str,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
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
    let raw = to_bytes(resp.into_body(), 2 * 1024 * 1024).await.unwrap();
    let val: Value = serde_json::from_slice(&raw).unwrap_or_else(|e| {
        panic!(
            "{method} {uri} non-JSON ({status}): {e}; raw={}",
            String::from_utf8_lossy(&raw)
        )
    });
    (status, val)
}

/// Start a tiny upstream HTTP server: `/` returns 200 HTML, `/missing` returns 404,
/// `/blank` returns 200 with an empty body.
async fn spawn_upstream() -> u16 {
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(|| async {
            (
                [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                "<html><body><h1>hello kore</h1></body></html>",
            )
        }),
    )
    .route("/missing", axum::routing::get(|| async { StatusCode::NOT_FOUND }))
    .route(
        "/blank",
        axum::routing::get(|| async {
            (
                [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                "<html><body></body></html>",
            )
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

async fn create_session_and_block(app: &axum::Router, tok: &str, flavor: &str, cfg: Value) -> String {
    let (sc, sess) = send_req(app, "POST", "/api/v2/call/session.create", Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::OK, "session.create failed: {sess}");
    let sid = sess["session_id"].as_str().expect("session_id").to_string();
    let (sc, blk) = send_req(
        app,
        "POST",
        "/api/v2/call/session.new_block",
        Some(tok),
        Some(json!({
            "session_id": sid,
            "flavor": flavor,
            "panel_config": cfg,
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "session.new_block failed: {blk}");
    blk["block_id"].as_str().expect("block_id").to_string()
}

#[tokio::test]
async fn e2e_panel_telemetry_and_verify_browser_file_terminal() {
    let root = tmp_root("verify");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let boot = boot_v2_1(&rt, Some(&cfg), "v083-box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(boot.pty.clone());

    let tok = "v083-master-token";
    let st = DaemonState::new(
        "v083-box".into(),
        "V083 Box".into(),
        "v083-box".into(),
        "127.0.0.1".into(),
        8198,
        tok.into(),
        None,
        None,
        boot.pty.clone(),
        &rt,
    )
    .with_v2_1(boot.identity.clone(), boot.model_store.clone());
    let app = build_router(st.clone());

    let port = spawn_upstream().await;
    let base = format!("http://127.0.0.1:{port}");

    // --- Browser panel: 200 HTML passes verify ---
    let bid = create_session_and_block(&app, tok, "browser", json!({ "url": format!("{base}/") })).await;

    // Auth gate: unauthenticated caller gets 401 on telemetry/verify.
    let (sc, _) = send_req(&app, "POST", &format!("/api/v2/blocks/{bid}/verify"), None, Some(json!({}))).await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);

    let (sc, v) = send_req(&app, "POST", &format!("/api/v2/blocks/{bid}/verify"), Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::OK, "verify failed: {v}");
    assert_eq!(v["verified"], true, "200 HTML should verify: {v}");
    assert_eq!(v["verify"]["panel_kind"], "browser");
    assert_eq!(v["verify"]["diagnostics"]["http_status"], 200);

    // Telemetry ingest + read-back (sanitized).
    let (sc, v) = send_req(
        &app,
        "POST",
        &format!("/api/v2/blocks/{bid}/telemetry"),
        Some(tok),
        Some(json!({
            "kind": "browser",
            "load_state": "loaded",
            "http_status": 200,
            "title": "Hello",
            "console_errors": [],
            "dom_text_preview": "hello kore",
            "unknown_field": {"ignored": true}
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "telemetry post failed: {v}");
    let (sc, v) = send_req(&app, "GET", &format!("/api/v2/blocks/{bid}/telemetry"), Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(v["telemetry"]["load_state"], "loaded");
    assert_eq!(v["telemetry"]["http_status"], 200);
    assert!(v["telemetry"].get("unknown_field").is_none(), "unknown fields dropped: {v}");

    // Telemetry reporting client errors must fail verify even though server probe is 200.
    let (sc, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/blocks/{bid}/telemetry"),
        Some(tok),
        Some(json!({ "kind": "browser", "load_state": "loaded", "page_errors": ["TypeError: x is undefined"] })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK);
    let (sc, v) = send_req(&app, "POST", &format!("/api/v2/blocks/{bid}/verify"), Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(v["verified"], false, "client page error must fail verify: {v}");

    // Oversized telemetry body rejected (413).
    let big = "x".repeat(70 * 1024);
    let (sc, _) = send_req(
        &app,
        "POST",
        &format!("/api/v2/blocks/{bid}/telemetry"),
        Some(tok),
        Some(json!({ "kind": "browser", "title": big })),
    )
    .await;
    assert_eq!(sc, StatusCode::PAYLOAD_TOO_LARGE);

    // --- Browser panel pointing at 404 upstream fails verify ---
    let bid404 = create_session_and_block(&app, tok, "browser", json!({ "url": format!("{base}/missing") })).await;
    let (sc, v) = send_req(&app, "POST", &format!("/api/v2/blocks/{bid404}/verify"), Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(v["verified"], false, "404 upstream must fail verify: {v}");
    assert_eq!(v["verify"]["diagnostics"]["http_status"], 404);

    // --- Blank HTML body fails verify ---
    let bidblank = create_session_and_block(&app, tok, "browser", json!({ "url": format!("{base}/blank") })).await;
    let (sc, v) = send_req(&app, "POST", &format!("/api/v2/blocks/{bidblank}/verify"), Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(v["verified"], false, "blank HTML body must fail verify: {v}");

    // --- File panel: existing file passes, missing file fails ---
    let existing = root.join("existing.txt");
    std::fs::write(&existing, "hello\n").unwrap();
    let bidfile = create_session_and_block(
        &app,
        tok,
        "file",
        json!({ "path": existing.to_string_lossy() }),
    )
    .await;
    let (sc, v) = send_req(&app, "POST", &format!("/api/v2/blocks/{bidfile}/verify"), Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(v["verified"], true, "existing file should verify: {v}");
    assert_eq!(v["verify"]["panel_kind"], "file");

    let missing = root.join("missing.txt");
    let bidmiss = create_session_and_block(
        &app,
        tok,
        "file",
        json!({ "path": missing.to_string_lossy() }),
    )
    .await;
    let (sc, v) = send_req(&app, "POST", &format!("/api/v2/blocks/{bidmiss}/verify"), Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(v["verified"], false, "missing file must fail verify: {v}");

    // --- Terminal panel (no url/path): running block verifies ---
    let bidterm = create_session_and_block(&app, tok, "terminal", json!({})).await;
    // Give the PTY a moment to come up.
    let mut verified = false;
    for _ in 0..20 {
        let (sc, v) = send_req(&app, "POST", &format!("/api/v2/blocks/{bidterm}/verify"), Some(tok), Some(json!({}))).await;
        assert_eq!(sc, StatusCode::OK);
        if v["verified"] == true {
            verified = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(verified, "running terminal block should verify");

    // --- Unknown block returns 404 ---
    let (sc, _) = send_req(&app, "POST", "/api/v2/blocks/block:nope/verify", Some(tok), Some(json!({}))).await;
    assert_eq!(sc, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn e2e_pwa_png_icons_served() {
    let root = tmp_root("pwa");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");
    let boot = boot_v2_1(&rt, Some(&cfg), "v083-pwa".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(boot.pty.clone());
    let st = DaemonState::new(
        "v083-pwa".into(),
        "V083 PWA".into(),
        "v083-pwa".into(),
        "127.0.0.1".into(),
        8198,
        "v083-pwa-token".into(),
        None,
        None,
        boot.pty.clone(),
        &rt,
    )
    .with_v2_1(boot.identity.clone(), boot.model_store.clone());
    let app = build_router(st.clone());

    let routes = [
        ("/icon-192.png", "image/png"),
        ("/icon-512.png", "image/png"),
        ("/apple-touch-icon.png", "image/png"),
        ("/icon.svg", "image/svg+xml"),
        ("/manifest.webmanifest", "application/manifest+json; charset=utf-8"),
    ];
    for (path, ctype) in routes {
        let req = Request::builder().method("GET").uri(path).body(Body::empty()).unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{path} should be served");
        assert_eq!(
            resp.headers().get("content-type").and_then(|v| v.to_str().ok()),
            Some(ctype),
            "{path} content-type"
        );
        let raw = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        assert!(!raw.is_empty(), "{path} body");
        if path.ends_with(".png") {
            assert_eq!(&raw[..8], b"\x89PNG\r\n\x1a\n", "{path} PNG signature");
        }
    }
}
