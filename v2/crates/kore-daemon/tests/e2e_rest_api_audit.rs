//! Fast end-to-end integration audit of the 6 daemon REST API families consumed by
//! Native Apple & Web Workbench views:
//! 1. `/api/v2/fs/*` (`list`, `read`, `write`, `mkdir`, `delete`)
//! 2. `/api/v2/sysinfo` (real CPU %, RAM, Disk, Uptime on both Linux & macOS)
//! 3. `/api/v2/shares` (`GET`, `POST`, `DELETE`, `DELETE /:id`, `/api/v2/share/:token`)
//! 4. `/api/v2/tunnels` (`GET`, `POST`, `DELETE`, `DELETE /:id` + real TCP forwarding)
//! 5. `/api/v2/pair`, `/api/v2/pair/claim`, `/api/v2/pair/devices`, `/api/v2/pair/revoke`
//! 6. `/api/v2/notify/*` (`GET/POST /api/v2/notify/config`, `POST /api/v2/notify/test`, `GET /api/v2/notify/history`)

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use kore_daemon::boot::boot_v2_1;
use kore_daemon::server::{build_router, DaemonState};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt as _;
use uuid::Uuid;

fn tmp_root(tag: &str) -> PathBuf {
    // Use `/tmp` explicitly so `/api/v2/fs/*` workspace sandbox allows the test root
    // on both Linux and macOS (`/tmp` -> `/private/tmp`).
    let dir = PathBuf::from("/tmp").join(format!("kore-api-audit-{tag}-{}", &Uuid::new_v4().simple().to_string()[..8]));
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
    let val: Value = serde_json::from_slice(&raw)
        .unwrap_or_else(|e| panic!("{method} {uri} returned non-JSON ({status}): {e}; raw={}", String::from_utf8_lossy(&raw)));
    (status, val)
}

#[tokio::test]
async fn e2e_rest_api_all_six_workbench_families() {
    let root = tmp_root("all6");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let boot = boot_v2_1(&rt, Some(&cfg), "audit-box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(boot.pty.clone());

    let tok = "audit-master-token";
    let st = DaemonState::new(
        "audit-box".into(),
        "Audit Box".into(),
        "audit-box".into(),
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

    // =========================================================================
    // 1. /api/v2/fs/* (mkdir, write, list, read, delete + sandbox hardening)
    // =========================================================================
    let work_dir = root.join("fs-work");
    let work_dir_s = work_dir.to_string_lossy().to_string();

    let (sc, v) = send_req(&app, "POST", "/api/v2/fs/mkdir", Some(tok), Some(json!({ "path": work_dir_s }))).await;
    assert_eq!(sc, StatusCode::OK, "mkdir failed: {v}");
    assert_eq!(v["ok"], true);
    assert!(v["path"].as_str().is_some_and(|p| p.ends_with("fs-work")));

    // Empty path must be rejected (400), never silently accepted.
    let (sc, v) = send_req(&app, "POST", "/api/v2/fs/mkdir", Some(tok), Some(json!({ "path": "   " }))).await;
    assert_eq!(sc, StatusCode::BAD_REQUEST, "empty mkdir must 400: {v}");
    assert_eq!(v["ok"], false);

    // UTF-8 write via POST /api/v2/fs/write
    let file_a = work_dir.join("hello.txt");
    let file_a_s = file_a.to_string_lossy().to_string();
    let (sc, v) = send_req(
        &app,
        "POST",
        "/api/v2/fs/write",
        Some(tok),
        Some(json!({ "path": file_a_s, "content": "hello-kore-v2.1\nline2\n" })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "fs/write UTF-8 failed: {v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["bytes"], 22);

    // Base64 write with create_dirs: true
    let file_b = work_dir.join("sub/nested.txt");
    let file_b_s = file_b.to_string_lossy().to_string();
    let (sc, v) = send_req(
        &app,
        "POST",
        "/api/v2/fs/write",
        Some(tok),
        Some(json!({
            "path": file_b_s,
            "data_b64": B64.encode(b"nested-b64-payload"),
            "create_dirs": true
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "fs/write b64 failed: {v}");
    assert_eq!(v["ok"], true);

    // List directory
    let (sc, v) = send_req(
        &app,
        "GET",
        &format!("/api/v2/fs/list?path={}", work_dir_s),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "fs/list failed: {v}");
    assert_eq!(v["ok"], true);
    let names: Vec<&str> = v["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["name"].as_str())
        .collect();
    assert!(names.contains(&"hello.txt"), "missing hello.txt in {names:?}");
    assert!(names.contains(&"sub"), "missing sub in {names:?}");

    // Read file
    let (sc, v) = send_req(
        &app,
        "GET",
        &format!("/api/v2/fs/read?path={}", file_a_s),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "fs/read failed: {v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["content"], "hello-kore-v2.1\nline2\n");
    assert_eq!(v["text"], "hello-kore-v2.1\nline2\n");
    assert_eq!(v["binary"], false);

    // Sandbox rejection outside workspace roots
    let (sc, v) = send_req(
        &app,
        "POST",
        "/api/v2/fs/write",
        Some(tok),
        Some(json!({ "path": "/etc/kore-must-not-write", "content": "nope" })),
    )
    .await;
    assert_eq!(sc, StatusCode::BAD_REQUEST, "sandbox escape must 400: {v}");
    assert_eq!(v["ok"], false);

    // Delete file and nested directory
    let (sc, v) = send_req(&app, "POST", "/api/v2/fs/delete", Some(tok), Some(json!({ "path": file_a_s }))).await;
    assert_eq!(sc, StatusCode::OK, "fs/delete file failed: {v}");
    assert_eq!(v["ok"], true);
    assert!(!file_a.exists());

    let (sc, v) = send_req(&app, "POST", "/api/v2/fs/delete", Some(tok), Some(json!({ "path": work_dir_s }))).await;
    assert_eq!(sc, StatusCode::OK, "fs/delete dir failed: {v}");
    assert_eq!(v["ok"], true);
    assert!(!work_dir.exists());

    // =========================================================================
    // 2. /api/v2/sysinfo (real CPU %, RAM, Disk, Uptime on Linux AND macOS)
    // =========================================================================
    let (sc, v) = send_req(&app, "GET", "/api/v2/sysinfo?local=1", Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "sysinfo failed: {v}");
    assert_eq!(v["ok"], true);
    assert_eq!(v["self_ip"], "127.0.0.1");
    let m = &v["nodes"]["127.0.0.1"];
    assert!(m.is_object(), "missing nodes[127.0.0.1]: {v}");
    assert!(m["cpus"].as_u64().unwrap_or(0) >= 1, "cpus must be >= 1: {m}");
    let cpu_pct = m["cpu_percent"].as_f64().expect("cpu_percent must be f64");
    assert!((0.0..=100.0).contains(&cpu_pct), "cpu_percent out of range: {cpu_pct}");
    let mem_total = m["mem_total_kb"].as_u64().unwrap_or(0);
    let mem_avail = m["mem_avail_kb"].as_u64().unwrap_or(0);
    let mem_used = m["mem_used_kb"].as_u64().unwrap_or(0);
    let mem_pct = m["mem_percent"].as_f64().expect("mem_percent must be f64");
    assert!(mem_total > 0, "mem_total_kb must be > 0 on both Linux & macOS: {m}");
    assert!(mem_avail <= mem_total, "mem_avail_kb <= mem_total_kb: {m}");
    assert_eq!(mem_used, mem_total - mem_avail);
    assert!((0.0..=100.0).contains(&mem_pct), "mem_percent out of range: {mem_pct}");
    let disk_total = m["disk_total_kb"].as_u64().unwrap_or(0);
    let disk_pct = m["disk_percent"].as_f64().expect("disk_percent must be f64");
    assert!(disk_total > 0, "disk_total_kb must be > 0: {m}");
    assert!((0.0..=100.0).contains(&disk_pct), "disk_percent out of range: {disk_pct}");
    assert!(m["uptime_s"].as_u64().unwrap_or(0) > 0, "uptime_s must be > 0 on both Linux & macOS: {m}");
    assert!(m["load1"].as_f64().is_some_and(f64::is_finite), "load1 finite: {m}");

    // =========================================================================
    // 3. /api/v2/shares (GET, POST, DELETE, DELETE /:id)
    // =========================================================================
    // Create a real local block so share creation exercises object-model resolution.
    let (sc, blk_v) = send_req(
        &app,
        "POST",
        "/api/v2/blocks",
        Some(tok),
        Some(json!({
            "name": "share-target",
            "cwd": "/tmp",
            "command": ["/bin/sh", "-c", "echo SHARE-OK; sleep 30"]
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "create block for share failed: {blk_v}");
    let blk_id = blk_v["entity_id"].as_str().unwrap().to_string();
    let blk_name = blk_v["name"].as_str().unwrap().to_string();

    let (sc, sh1) = send_req(
        &app,
        "POST",
        "/api/v2/shares",
        Some(tok),
        Some(json!({
            "node_ip": "127.0.0.1",
            "name": blk_name,
            "ttl_s": 600,
            "label": "Audit Share 1"
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "POST /api/v2/shares failed: {sh1}");
    assert_eq!(sh1["ok"], true);
    let sh1_id = sh1["share"]["id"].as_str().unwrap().to_string();
    let sh1_tok = sh1["share"]["token"].as_str().unwrap().to_string();
    assert_eq!(sh1["share"]["block_id"], blk_id);

    // Filtered GET /api/v2/shares?node_ip=127.0.0.1&name=<blk_name> MUST find it!
    let (sc, listed) = send_req(
        &app,
        "GET",
        &format!("/api/v2/shares?node_ip=127.0.0.1&name={blk_name}"),
        Some(tok),
        None,
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "GET /api/v2/shares failed: {listed}");
    assert_eq!(listed["ok"], true);
    assert!(
        listed["shares"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == sh1_id),
        "filtered shares must include created share: {listed}"
    );

    // Public share info endpoint resolves target block cleanly
    let (sc, info_v) = send_req(&app, "GET", &format!("/api/v2/share/{sh1_tok}"), None, None).await;
    assert_eq!(sc, StatusCode::OK, "GET /api/v2/share/:token failed: {info_v}");
    assert_eq!(info_v["ok"], true);
    assert!(info_v["session"].is_object());

    // DELETE /api/v2/shares/:id
    let (sc, del_v) = send_req(&app, "DELETE", &format!("/api/v2/shares/{sh1_id}"), Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "DELETE /api/v2/shares/:id failed: {del_v}");
    assert_eq!(del_v["ok"], true);
    let (sc, _) = send_req(&app, "DELETE", &format!("/api/v2/shares/{sh1_id}"), Some(tok), None).await;
    assert_eq!(sc, StatusCode::NOT_FOUND);

    // Create second share and delete via DELETE /api/v2/shares?id=...
    let (sc, sh2) = send_req(
        &app,
        "POST",
        "/api/v2/shares",
        Some(tok),
        Some(json!({ "block_id": blk_id, "ttl_s": 300, "label": "Audit Share 2" })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "second share failed: {sh2}");
    let sh2_id = sh2["share"]["id"].as_str().unwrap().to_string();
    let (sc, del2) = send_req(&app, "DELETE", &format!("/api/v2/shares?id={sh2_id}"), Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "DELETE /api/v2/shares?id= failed: {del2}");
    assert_eq!(del2["ok"], true);

    // Clean up test block via DELETE /api/v2/blocks/:id
    let (sc, _) = send_req(&app, "DELETE", &format!("/api/v2/blocks/{blk_id}"), Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK);

    // =========================================================================
    // 4. /api/v2/tunnels (GET, POST, DELETE, DELETE /:id + real TCP forwarding)
    // =========================================================================
    let echo_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let echo_port = echo_srv.local_addr().unwrap().port();
    let echo_task = tokio::spawn(async move {
        while let Ok((mut s, _)) = echo_srv.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let (sc, v) = send_req(&app, "GET", "/api/v2/tunnels", Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK);
    assert_eq!(v["ok"], true);
    assert!(v["tunnels"].as_array().unwrap().is_empty());

    let (sc, tun1) = send_req(
        &app,
        "POST",
        "/api/v2/tunnels",
        Some(tok),
        Some(json!({ "listen_port": 0, "target_host": "127.0.0.1", "target_port": echo_port })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "POST /api/v2/tunnels failed: {tun1}");
    assert_eq!(tun1["ok"], true);
    let tun1_id = tun1["tunnel"]["id"].as_str().unwrap().to_string();
    let tun1_port = tun1["tunnel"]["listen_port"].as_u64().unwrap() as u16;
    assert!(tun1_port > 0);

    // Verify real data forwarding through the tunnel
    let mut cli = TcpStream::connect(("127.0.0.1", tun1_port)).await.unwrap();
    cli.write_all(b"kore-ping").await.unwrap();
    let mut buf = [0u8; 9];
    cli.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"kore-ping");
    drop(cli);

    // DELETE /api/v2/tunnels/:id
    let (sc, del_t1) = send_req(&app, "DELETE", &format!("/api/v2/tunnels/{tun1_id}"), Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "DELETE /api/v2/tunnels/:id failed: {del_t1}");
    assert_eq!(del_t1["ok"], true);
    assert!(del_t1["tunnels"].as_array().unwrap().is_empty());

    // Create second tunnel and delete via DELETE /api/v2/tunnels?id=...
    let (sc, tun2) = send_req(
        &app,
        "POST",
        "/api/v2/tunnels",
        Some(tok),
        Some(json!({ "listen_port": 0, "target_host": "127.0.0.1", "target_port": echo_port })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK);
    let tun2_id = tun2["tunnel"]["id"].as_str().unwrap().to_string();
    let (sc, del_t2) = send_req(&app, "DELETE", &format!("/api/v2/tunnels?id={tun2_id}"), Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "DELETE /api/v2/tunnels?id= failed: {del_t2}");
    assert_eq!(del_t2["ok"], true);
    echo_task.abort();

    // =========================================================================
    // 5. /api/v2/pair, /api/v2/pair/claim, /api/v2/pair/devices, /api/v2/pair/revoke
    // =========================================================================
    // Empty body POST /api/v2/pair must succeed using default daemon addrs
    let (sc, pair_v) = send_req(&app, "POST", "/api/v2/pair", Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "POST /api/v2/pair (empty body) failed: {pair_v}");
    assert_eq!(pair_v["ok"], true);
    let pair_code = pair_v["code"].as_str().unwrap().to_string();
    assert!(pair_v["uri"].as_str().unwrap().starts_with("kore://pair?"));

    // Claim single-use code
    let (sc, claim_v) = send_req(
        &app,
        "POST",
        "/api/v2/pair/claim",
        None,
        Some(json!({ "code": pair_code, "device_name": "Audit iPad", "client_kind": "ios" })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "POST /api/v2/pair/claim failed: {claim_v}");
    assert_eq!(claim_v["ok"], true);
    let dev_tok = claim_v["token"].as_str().unwrap().to_string();
    let dev_id = claim_v["token_id"].as_str().unwrap().to_string();

    // Replay must fail 401
    let (sc, _) = send_req(
        &app,
        "POST",
        "/api/v2/pair/claim",
        None,
        Some(json!({ "code": pair_code, "device_name": "Replay" })),
    )
    .await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);

    // Paired device token authenticates /api/v2/host
    let (sc, host_v) = send_req(&app, "GET", "/api/v2/host", Some(&dev_tok), None).await;
    assert_eq!(sc, StatusCode::OK, "paired token auth failed: {host_v}");
    assert_eq!(host_v["ok"], true);

    // GET /api/v2/pair/devices lists the claimed device
    let (sc, devs_v) = send_req(&app, "GET", "/api/v2/pair/devices", Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "GET /api/v2/pair/devices failed: {devs_v}");
    assert_eq!(devs_v["ok"], true);
    assert!(
        devs_v["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["token_id"] == dev_id && d["device_name"] == "Audit iPad"),
        "claimed device missing: {devs_v}"
    );

    // POST /api/v2/pair/revoke revokes the device
    let (sc, rev_v) = send_req(
        &app,
        "POST",
        "/api/v2/pair/revoke",
        Some(tok),
        Some(json!({ "token_id": dev_id })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "POST /api/v2/pair/revoke failed: {rev_v}");
    assert_eq!(rev_v["ok"], true);

    // Revoked device token is now rejected (401)
    let (sc, _) = send_req(&app, "GET", "/api/v2/host", Some(&dev_tok), None).await;
    assert_eq!(sc, StatusCode::UNAUTHORIZED);

    // =========================================================================
    // 6. /api/v2/notify/* (GET/POST /api/v2/notify/config, test, history)
    // =========================================================================
    let (sc, ncfg) = send_req(&app, "GET", "/api/v2/notify/config", Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "GET /api/v2/notify/config failed: {ncfg}");
    assert_eq!(ncfg["ok"], true);
    assert_eq!(ncfg["enabled"], false);
    assert!(ncfg["channels"].is_array());

    // Local mock webhook server for real POST /api/v2/notify/test verification
    let hook_srv = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_port = hook_srv.local_addr().unwrap().port();
    let hook_hits = Arc::new(AtomicUsize::new(0));
    let hook_hits_c = Arc::clone(&hook_hits);
    let hook_task = tokio::spawn(async move {
        while let Ok((mut s, _)) = hook_srv.accept().await {
            let h = Arc::clone(&hook_hits_c);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                h.fetch_add(1, Ordering::SeqCst);
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await;
            });
        }
    });

    let (sc, nset) = send_req(
        &app,
        "POST",
        "/api/v2/notify/config",
        Some(tok),
        Some(json!({
            "enabled": true,
            "cooldown_s": 30,
            "channels": [{
                "id": "audit-wh",
                "type": "webhook",
                "url": format!("http://127.0.0.1:{hook_port}/hook"),
                "enabled": true
            }]
        })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "POST /api/v2/notify/config failed: {nset}");
    assert_eq!(nset["ok"], true);
    assert_eq!(nset["enabled"], true);
    assert_eq!(nset["cooldown_s"], 30);
    assert_eq!(nset["channels"].as_array().unwrap().len(), 1);
    // Untouched default `events` field was preserved by merge!
    assert_eq!(nset["events"]["done"], true);

    // POST /api/v2/notify/test delivers to mock webhook
    let (sc, ntest) = send_req(
        &app,
        "POST",
        "/api/v2/notify/test",
        Some(tok),
        Some(json!({ "channel_id": "audit-wh", "title": "Audit", "body": "Ping" })),
    )
    .await;
    assert_eq!(sc, StatusCode::OK, "POST /api/v2/notify/test failed: {ntest}");
    assert_eq!(ntest["ok"], true);
    assert_eq!(hook_hits.load(Ordering::SeqCst), 1);

    // GET /api/v2/notify/history records the test delivery
    let (sc, nhist) = send_req(&app, "GET", "/api/v2/notify/history", Some(tok), None).await;
    assert_eq!(sc, StatusCode::OK, "GET /api/v2/notify/history failed: {nhist}");
    assert_eq!(nhist["ok"], true);
    assert_eq!(nhist["enabled"], true);
    assert_eq!(nhist["history"].as_array().unwrap().len(), 1);
    assert_eq!(nhist["history"][0]["ok"], true);

    hook_task.abort();
}
