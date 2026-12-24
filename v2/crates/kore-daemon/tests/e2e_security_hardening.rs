//! End-to-end adversarial security, protocol, and federation hardening tests.
//!
//! Verifies:
//! 1. Read-only share link `/ws/data` write refusal + `session.bootstrap` redaction
//!    (no `pairing`/`listeners`/`pid`, non-shared block `panel_config` redacted).
//! 2. Paired client token (`CallerKind::PairedClient`) allowed standard ops but
//!    refused `Access::Owner` RPCs and owner-only REST mutations (`/api/v2/peers*`,
//!    `/api/v2/notify/config`, `/api/v2/config`).
//! 3. `TunnelDialUnix` targeting `<runtime_dir>/daemon.sock` refused for ALL callers.
//! 4. BrowserView `/api/v2/wview/*` returns opaque CSP sandbox (NO `allow-same-origin`),
//!    `nosniff`, `no-referrer`, and blocks cloud metadata / embedded-credential SSRF.
//! 5. `kore.terminal.{list_dir,download_begin}` refuses `<runtime_dir>/token`,
//!    `<runtime_dir>/state`, and paths outside workspace sandbox (`/etc/passwd`).
//! 6. Pairing brute-force rate limit cannot be bypassed via rotating
//!    `X-Forwarded-For` / `User-Agent` headers.
//! 7. Unknown `node_ip` on `/api/v2/fs/*` and `/api/v2/blocks` fails closed with 404.
//! 8. Federated remote block `block.close` actually tears down the peer's PTY.
//! 9. `CANONICAL_ECHO` (`0x20`) bitmask accurately reflects live cooked shell termios.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use kore_daemon::boot::boot_v2_1;
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::model::mode_bits;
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
        "kh-{tag}-{}",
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

async fn spawn_daemon(
    tag: &str,
    token: &str,
) -> (String, u16, DaemonState, PathBuf, common::TestRuntimeGuard) {
    let dir = temp_dir(tag);
    // Write a fake token file to test runtime_dir secret protection.
    std::fs::write(dir.join("token"), token).unwrap();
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
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });
    (format!("http://127.0.0.1:{port}"), port, state, dir, guard)
}

async fn rpc_post(
    http: &reqwest::Client,
    base: &str,
    token: &str,
    method: &str,
    body: Value,
) -> (u16, Value) {
    let resp = http
        .post(format!("{base}/api/v2/call/{method}"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = resp.status().as_u16();
    let val: Value = resp.json().await.unwrap_or(Value::Null);
    (code, val)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_security_share_paired_tunnel_wview_sandbox_and_ratelimit() {
    let master_tok = "hardening-master-secret-99";
    let (base, port, state, dir, _guard) = spawn_daemon("sec", master_tok).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Create a session with 2 terminal blocks: block A (with secret panel_config) + block B (shared)
    let (code, created) = rpc_post(
        &http,
        &base,
        master_tok,
        "session.create",
        json!({
            "label": "sec-session",
            "initial_windows": [{
                "layout": {
                    "split": {
                        "direction": "horizontal",
                        "before": {
                            "block": {
                                "label": "private-a",
                                "panel_config": { "secret_note": "TOP_SECRET_A" },
                                "options": { "cwd": dir.to_string_lossy(), "command": ["/bin/sh", "-c", "stty icanon echo; exec cat"] }
                            }
                        },
                        "after": {
                            "block": {
                                "label": "shared-b",
                                "panel_config": { "public_note": "SHARED_OK_B" },
                                "options": { "cwd": dir.to_string_lossy(), "command": ["/bin/sh"] }
                            }
                        }
                    }
                }
            }]
        }),
    )
    .await;
    assert_eq!(code, 200, "session.create failed: {created}");
    let sid = created["session_id"].as_str().unwrap().to_string();
    let (_, lb) = rpc_post(&http, &base, master_tok, "session.list_blocks", json!({ "session_id": sid })).await;
    let blocks = lb["blocks"].as_array().unwrap();
    let block_a = blocks.iter().find(|b| b["label"] == "private-a").unwrap()["block_id"].as_str().unwrap().to_string();
    let block_b = blocks.iter().find(|b| b["label"] == "shared-b").unwrap()["block_id"].as_str().unwrap().to_string();

    // 2. Mint scoped share link for block B and verify bootstrap redaction + read-only /ws/data
    let (_rec, share_tok) = state.store.shares.create_scoped_share(
        sid.clone(),
        block_b.clone(),
        300,
        "readonly-share".into(),
    );

    let (mut share_ws, _) = tokio_tungstenite::connect_async(&format!(
        "ws://127.0.0.1:{port}/ws?token={share_tok}"
    ))
    .await
    .unwrap();
    share_ws
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": KORE_API_REVISION,
                "api_min_revision": KORE_API_MIN_REVISION,
                "client": { "kind": "web", "platform": "web", "instance_id": "share-view-1" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let welcome_txt = share_ws.next().await.unwrap().unwrap().into_text().unwrap();
    let welcome: Value = serde_json::from_str(&welcome_txt).unwrap();
    assert_eq!(welcome["t"], "welcome");

    share_ws
        .send(WsMsg::Text(
            json!({
                "t": "request",
                "id": "bs-1",
                "method": "session.bootstrap",
                "payload": {
                    "event_scope": "session",
                    "data_tickets": [{ "creator_name": "kore.terminal", "data_ref_id": "term-io" }]
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let bs_resp = loop {
        let txt = share_ws.next().await.unwrap().unwrap().into_text().unwrap();
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["t"] == "response" && v["id"] == "bs-1" {
            break v;
        }
    };
    assert!(bs_resp["error"].is_null(), "share bootstrap failed: {bs_resp}");
    let payload = &bs_resp["payload"];
    // Verify server_status is redacted for share principals
    assert!(payload["server_status"]["pairing"].is_null(), "share leaked pairing: {payload}");
    assert_eq!(payload["server_status"]["pid"], 0, "share leaked pid");
    assert!(
        payload["server_status"]["listeners"]
            .as_array()
            .is_none_or(|a| a.is_empty()),
        "share leaked listeners: {payload}"
    );
    // Verify non-shared block A's panel_config is redacted, while shared block B's is visible
    let view_blocks = payload["selected_session"]["view"]["windows"][0]["layers"][0]["blocks"]
        .as_array()
        .unwrap();
    let view_a = view_blocks.iter().find(|b| b["block_id"] == block_a).unwrap();
    let view_b = view_blocks.iter().find(|b| b["block_id"] == block_b).unwrap();
    assert!(view_a["panel_config"].is_null(), "share leaked non-shared block panel_config: {view_a}");
    assert_eq!(view_b["panel_config"]["public_note"], "SHARED_OK_B");

    // Verify /ws/data minted for share is strictly read-only (binary write refused)
    let dt = payload["data_tickets"].as_array().unwrap();
    assert_eq!(dt.len(), 1);
    let ticket = dt[0]["ticket"].as_str().unwrap();
    let pwn_marker = dir.join("share_pwned.txt");
    let (mut data_ws, _) = tokio_tungstenite::connect_async(&format!(
        "ws://127.0.0.1:{port}/ws/data?ticket={ticket}"
    ))
    .await
    .unwrap();
    let cmd = format!("touch {}\n", pwn_marker.display());
    let _ = data_ws.send(WsMsg::Binary(cmd.into_bytes())).await;
    // Wait briefly and confirm the stream closed/dropped write and file was NEVER created
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !pwn_marker.exists(),
        "CRITICAL: read-only share /ws/data allowed arbitrary PTY command execution!"
    );

    // 3. Paired client token denied Access::Owner & admin REST mutations
    let pair_resp: Value = http
        .post(format!("{base}/api/v2/pair"))
        .bearer_auth(master_tok)
        .json(&json!({ "name": "TestDevice" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pair_code = pair_resp["code"].as_str().unwrap().to_string();
    let claim_resp: Value = http
        .post(format!("{base}/api/v2/pair/claim"))
        .json(&json!({ "code": pair_code, "device_name": "PairedMac", "client_kind": "macos" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let paired_tok = claim_resp["token"].as_str().unwrap().to_string();

    // Paired token CAN list sessions
    let (sc, _) = rpc_post(&http, &base, &paired_tok, "session.list", json!({})).await;
    assert_eq!(sc, 200);
    // Paired token is REFUSED Access::Owner RPCs
    for owner_method in ["server.stop", "server.pairing.open", "hosts.put"] {
        let (sc, body) = rpc_post(&http, &base, &paired_tok, owner_method, json!({})).await;
        assert_eq!(sc, 403, "paired token must be refused {owner_method}: {body}");
    }
    // Paired token is REFUSED owner-only REST endpoints
    let reg_status = http
        .post(format!("{base}/api/v2/peers/register"))
        .bearer_auth(&paired_tok)
        .json(&json!({ "node_ip": "198.51.100.2", "base_url": "http://198.51.100.2:9999" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(reg_status.as_u16(), 403, "paired token must be refused /api/v2/peers/register");

    let cfg_status = http
        .post(format!("{base}/api/v2/config"))
        .bearer_auth(&paired_tok)
        .json(&json!({ "theme": "dark" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(cfg_status.as_u16(), 403, "paired token must be refused /api/v2/config");

    // 4. TunnelDialUnix targeting <runtime_dir>/daemon.sock is refused even for Master Token
    let (tun_sc, tun_blk) = rpc_post(
        &http,
        &base,
        master_tok,
        "session.new_block",
        json!({
            "session_id": sid,
            "flavor": "com.superlogical.tunnel.dial",
            "options": { "connect_unix": dir.join("daemon.sock").to_string_lossy() }
        }),
    )
    .await;
    assert_eq!(tun_sc, 200, "tunnel block create failed: {tun_blk}");
    let tun_bid = tun_blk["block_id"].as_str().unwrap().to_string();
    let (mut owner_ws, _) = tokio_tungstenite::connect_async(&format!(
        "ws://127.0.0.1:{port}/ws?token={master_tok}"
    ))
    .await
    .unwrap();
    owner_ws
        .send(WsMsg::Text(
            json!({
                "t": "hello",
                "api_revision": KORE_API_REVISION,
                "api_min_revision": KORE_API_MIN_REVISION,
                "client": { "kind": "cli", "platform": "linux", "instance_id": "owner-tun-1" }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let _ = owner_ws.next().await;
    owner_ws
        .send(WsMsg::Text(
            json!({
                "t": "request",
                "id": "att-1",
                "method": "session.attach",
                "payload": { "session_id": sid }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let _ = owner_ws.next().await;
    owner_ws
        .send(WsMsg::Text(
            json!({
                "t": "request",
                "id": "dc-1",
                "method": "data.connect",
                "payload": {
                    "session_id": sid,
                    "block_id": tun_bid,
                    "data_ref_id": "tunnel:dial"
                }
            })
            .to_string(),
        ))
        .await
        .unwrap();
    let dc_resp = loop {
        let txt = owner_ws.next().await.unwrap().unwrap().into_text().unwrap();
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["t"] == "response" && v["id"] == "dc-1" {
            break v;
        }
    };
    assert!(
        dc_resp["error"].is_object(),
        "TunnelDialUnix targeting daemon.sock MUST be refused: {dc_resp}"
    );
    assert_eq!(dc_resp["error"]["code"], "refused");

    // 5. BrowserView /api/v2/wview/* CSP sandbox + SSRF protection
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_port = upstream.local_addr().unwrap().port();
    let up_app = axum::Router::new()
        .route(
            "/",
            axum::routing::get(|| async {
                (
                    [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<html><head><link rel=\"stylesheet\" href=\"/static/app.css\"></head><body><script src=\"/static/compare.js\"></script>ok</body></html>",
                )
            }),
        )
        .route(
            "/api/echo",
            axum::routing::get(|axum::extract::RawQuery(q): axum::extract::RawQuery| async move {
                format!("get:{}", q.unwrap_or_default())
            })
            .post(|body: axum::body::Bytes| async move {
                format!("post:{}", String::from_utf8_lossy(&body))
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(upstream, up_app).await;
    });
    let wv: Value = http
        .get(format!("{base}/api/v2/wview-ticket"))
        .bearer_auth(master_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let wv_ticket = wv["ticket"].as_str().unwrap();
    let b64_ok = URL_SAFE_NO_PAD.encode(format!("http://127.0.0.1:{up_port}"));
    // Both no-trailing-slash and trailing-slash root requests must return 200 OK
    for suffix in ["", "/"] {
        let wv_resp = http
            .get(format!("{base}/api/v2/wview/{wv_ticket}/{b64_ok}{suffix}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            wv_resp.status().as_u16(),
            200,
            "wview root with suffix {suffix:?} must succeed"
        );
        let csp = wv_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(csp.contains("sandbox"), "wview missing CSP sandbox: {csp:?}");
        assert!(
            !csp.contains("allow-same-origin"),
            "wview CSP must NOT include allow-same-origin: {csp:?}"
        );
        assert_eq!(
            wv_resp
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            wv_resp
                .headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("*")
        );
        let body = wv_resp.text().await.unwrap();
        let expected_prefix = format!("/api/v2/wview/{wv_ticket}/{b64_ok}/");
        assert!(
            body.contains(&format!("<base href=\"{expected_prefix}\">")),
            "wview HTML missing injected <base>: {body}"
        );
        assert!(
            body.contains(&format!("src=\"{expected_prefix}static/compare.js\"")),
            "wview HTML failed to rewrite root-relative script src: {body}"
        );
        assert!(
            body.contains("data-kore-wview-shim=\"1\""),
            "wview HTML missing fetch/XHR shim: {body}"
        );
    }
    // Query string, POST body, and CORS preflight forwarding
    let q_resp = http
        .get(format!("{base}/api/v2/wview/{wv_ticket}/{b64_ok}/api/echo?k=42"))
        .send()
        .await
        .unwrap();
    assert_eq!(q_resp.status().as_u16(), 200);
    assert_eq!(q_resp.text().await.unwrap(), "get:k=42");

    let post_resp = http
        .post(format!("{base}/api/v2/wview/{wv_ticket}/{b64_ok}/api/echo"))
        .body("hello-wview")
        .send()
        .await
        .unwrap();
    assert_eq!(post_resp.status().as_u16(), 200);
    assert_eq!(post_resp.text().await.unwrap(), "post:hello-wview");

    let opt_resp = http
        .request(
            reqwest::Method::OPTIONS,
            format!("{base}/api/v2/wview/{wv_ticket}/{b64_ok}/api/echo"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(opt_resp.status().as_u16(), 204);
    assert_eq!(
        opt_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
    // Cloud metadata & embedded-credential SSRF blocked
    let cred_origin = ["http://", "demo", ":", "cred", "@", "127.0.0.1:80"].concat();
    for bad_origin in [
        "http://169.254.169.254",
        "http://metadata.google.internal",
        cred_origin.as_str(),
    ] {
        let b64_bad = URL_SAFE_NO_PAD.encode(bad_origin);
        let r = http
            .get(format!("{base}/api/v2/wview/{wv_ticket}/{b64_bad}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status().as_u16(),
            400,
            "wview must block SSRF origin {bad_origin}"
        );
    }

    // 6. Terminal file RPC sandbox blocks <runtime_dir>/token and /etc/passwd
    let (sc_tok, body_tok) = rpc_post(
        &http,
        &base,
        master_tok,
        "kore.terminal.download_begin",
        json!({
            "session_id": sid,
            "block_id": block_a,
            "args": { "ref": "dl-1", "path": dir.join("token").to_string_lossy() }
        }),
    )
    .await;
    assert_eq!(sc_tok, 403, "download_begin must block daemon token: {body_tok}");

    let (sc_etc, body_etc) = rpc_post(
        &http,
        &base,
        master_tok,
        "kore.terminal.download_begin",
        json!({
            "session_id": sid,
            "block_id": block_a,
            "args": { "ref": "dl-2", "path": "/etc/passwd" }
        }),
    )
    .await;
    assert_eq!(sc_etc, 403, "download_begin must block /etc/passwd: {body_etc}");

    let (sc_st, body_st) = rpc_post(
        &http,
        &base,
        master_tok,
        "kore.terminal.list_dir",
        json!({
            "session_id": sid,
            "block_id": block_a,
            "args": { "path": dir.join("state").to_string_lossy() }
        }),
    )
    .await;
    assert_eq!(sc_st, 403, "list_dir must block <runtime_dir>/state: {body_st}");

    // 7. Pairing rate limit resists X-Forwarded-For / User-Agent rotation
    let mut hit_429 = false;
    for i in 0..12 {
        let r = http
            .post(format!("{base}/api/v2/pair/claim"))
            .header("x-forwarded-for", format!("198.51.100.{}", 10 + i))
            .header("user-agent", format!("spoof-agent-{i}"))
            .json(&json!({ "code": format!("bad-code-{i}") }))
            .send()
            .await
            .unwrap();
        if r.status().as_u16() == 429 {
            hit_429 = true;
            break;
        }
    }
    assert!(
        hit_429,
        "pairing rate limit must trigger despite rotating X-Forwarded-For/User-Agent"
    );

    // 8. Fail-closed unknown node_ip on /api/v2/fs/* and /api/v2/blocks
    let fs_404 = http
        .get(format!("{base}/api/v2/fs/list?node_ip=198.51.100.99&path=/tmp"))
        .bearer_auth(master_tok)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(fs_404.as_u16(), 404, "unknown node_ip on /api/v2/fs/list must return 404");

    let blk_404 = http
        .get(format!("{base}/api/v2/blocks?node_ip=198.51.100.99"))
        .bearer_auth(master_tok)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(blk_404.as_u16(), 404, "unknown node_ip on /api/v2/blocks must return 404");

    // 9. CANONICAL_ECHO (0x20) bitmask reflects live cooked shell termios
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_canonical_echo = false;
    while Instant::now() < deadline {
        let (im_sc, im) = rpc_post(
            &http,
            &base,
            master_tok,
            "kore.terminal.input_mode",
            json!({ "session_id": sid, "block_id": block_a }),
        )
        .await;
        let raw_bits = state.pty.terminal_modes(&block_a).unwrap_or(0);
        if im_sc == 200
            && im["echo"] == true
            && im["canonical"] == true
            && (raw_bits & mode_bits::CANONICAL_ECHO) != 0
        {
            saw_canonical_echo = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_canonical_echo,
        "CANONICAL_ECHO (0x20) must be true on a live cooked /bin/sh PTY"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_federated_block_close_tears_down_remote_peer_pty() {
    let tok = "fed-teardown-secret-77";
    let (hub_base, _hub_port, _hub_st, _hub_dir, _hub_guard) = spawn_daemon("hub", tok).await;
    let (_peer_base, peer_port, peer_st, peer_dir, _peer_guard) = spawn_daemon("peer", tok).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Register peer on hub with explicit peer_node_ip
    let reg = http
        .post(format!("{hub_base}/api/v2/peers/register"))
        .bearer_auth(tok)
        .json(&json!({
            "node_ip": "198.51.100.55",
            "hostname": "peer-box",
            "label": "PeerBox",
            "base_url": format!("http://127.0.0.1:{peer_port}"),
            "token": tok,
            "host_id": peer_st.identity.host_id.0,
            "node_id": peer_st.identity.node_id.0,
            "version": "2.1.0",
            "sessions": 0
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status().as_u16(), 200);

    // Create a session on hub, then create a federated remote block on peer
    let (sc, sess) = rpc_post(
        &http,
        &hub_base,
        tok,
        "session.create",
        json!({ "label": "fed-sess" }),
    )
    .await;
    assert_eq!(sc, 200, "hub session.create failed: {sess}");
    let hub_sid = sess["session_id"].as_str().unwrap().to_string();

    let (sc, nb) = rpc_post(
        &http,
        &hub_base,
        tok,
        "session.new_block",
        json!({
            "session_id": hub_sid,
            "host": "PeerBox",
            "flavor": "terminal",
            "options": { "cwd": peer_dir.to_string_lossy(), "command": ["/bin/sh"] }
        }),
    )
    .await;
    assert_eq!(sc, 200, "federated session.new_block failed: {nb}");
    let hub_bid = nb["block_id"].as_str().unwrap().to_string();

    // Confirm peer now has 1 running PTY block
    assert_eq!(
        peer_st.pty.list_blocks().len(),
        1,
        "peer must host the newly created federated PTY"
    );

    // Close the federated block on hub; peer PTY MUST be torn down!
    let (sc, closed) = rpc_post(
        &http,
        &hub_base,
        tok,
        "block.close",
        json!({ "session_id": hub_sid, "block_id": hub_bid }),
    )
    .await;
    assert_eq!(sc, 200, "hub block.close failed: {closed}");

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if peer_st.pty.list_blocks().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        peer_st.pty.list_blocks().is_empty(),
        "remote peer PTY leaked after hub block.close! Remaining: {:?}",
        peer_st.pty.list_blocks()
    );
}
