//! End-to-end tests for the daemon metrics scrape endpoint (`GET /metrics`).
//!
//! Covers:
//! 1. UDS scrape (peercred auth, no token) returns `200` + Prometheus
//!    `text/plain; version=0.0.4` with the stable metric contract and `kore_info`.
//! 2. TCP scrape requires auth (`401` without token; `200` with bearer or `?token=`).
//! 3. `?format=json` returns parsable JSON with `counters`/`histograms`/`gauges`/`info`.
//! 4. Live gauges reflect object-model state (`kore_sessions`).
//! 5. A mutation + event-producing RPC increases `kore_modelstore_flushes_total`
//!    and/or `kore_eventbus_publish_total`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use kore_daemon::server::{build_router, spawn_uds_listener, DaemonState};
use kore_pty::PtyManager;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixStream};
use uuid::Uuid;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "kore-metrics-{tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
    dir
}

/// Raw HTTP/1.1 GET over the local UDS, returning `(status, content_type, body)`.
async fn uds_get(sock: &Path, path: &str) -> (u16, String, String) {
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let mut stream = UnixStream::connect(sock).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut raw))
        .await
        .expect("timed out reading UDS response")
        .unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let content_type = head
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-type")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default();
    (status, content_type, body.to_string())
}

fn sum_labeled(series: &Value) -> u64 {
    series
        .as_object()
        .map(|map| map.values().filter_map(Value::as_u64).sum())
        .unwrap_or(0)
}

#[tokio::test]
async fn e2e_metrics_scrape_prometheus_and_json() {
    let rdir = temp_dir("scrape");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let pty = PtyManager::boot("metrics-host".into(), rdir.clone()).await.unwrap();
    guard.track(pty.clone());

    let token = "tok-metrics-e2e";
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let state = DaemonState::new(
        "metrics-host".into(),
        "metrics-host".into(),
        "metrics-host".into(),
        "127.0.0.1".into(),
        addr.port(),
        token.into(),
        None,
        None,
        Arc::clone(&pty),
        &rdir,
    );
    let app_tcp = build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(tcp, app_tcp).await;
    });
    let sock_path = rdir.join("daemon.sock");
    let uds_task = spawn_uds_listener(state.clone(), sock_path.clone()).await.unwrap();
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // --- 1. Auth: TCP requires token, UDS bypasses via SO_PEERCRED. ---
    let resp = http.get(format!("{base}/metrics")).send().await.unwrap();
    assert_eq!(resp.status().as_u16(), 401, "unauthenticated TCP /metrics must 401");
    let resp = http
        .get(format!("{base}/metrics?token=wrong-token"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 401, "wrong ?token must 401");
    let resp = http
        .get(format!("{base}/metrics"))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200, "bearer-authenticated TCP /metrics must 200");
    let ct = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(ct.starts_with("text/plain"), "TCP content-type: {ct}");
    let body = resp.text().await.unwrap();
    assert!(body.contains("kore_info{"), "TCP scrape missing kore_info: {body}");
    let resp = http
        .get(format!("{base}/metrics?token={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200, "?token= TCP /metrics must 200");

    // --- 2. UDS Prometheus scrape (no bearer token needed). ---
    let (status, ct, body) = uds_get(&sock_path, "/metrics").await;
    assert_eq!(status, 200, "UDS /metrics must 200: {body}");
    assert!(ct.starts_with("text/plain"), "UDS content-type: {ct}");
    assert!(ct.contains("version=0.0.4"), "content-type must be Prometheus 0.0.4: {ct}");
    for needle in [
        "# HELP kore_eventbus_publish_total Total EventBus publish operations.",
        "# TYPE kore_eventbus_publish_total counter",
        "kore_eventbus_publish_total ",
        "# TYPE kore_eventbus_publish_duration_seconds histogram",
        "kore_eventbus_publish_duration_seconds_bucket{le=\"0.00005\"}",
        "kore_eventbus_publish_duration_seconds_sum ",
        "kore_eventbus_publish_duration_seconds_count ",
        "kore_eventbus_dropped_total{reason=\"oversize\"}",
        "kore_outbox_dropped_total{reason=\"overflow\"}",
        "kore_longpoll_overflow_total ",
        "# TYPE kore_modelstore_mutations_total counter",
        "kore_modelstore_flushes_total{kind=\"sync\"}",
        "kore_modelstore_flushes_total{kind=\"background\"}",
        "kore_modelstore_flushes_total{kind=\"shutdown\"}",
        "kore_modelstore_flush_duration_seconds_bucket{le=\"0.0001\"}",
        "kore_modelstore_flush_bytes_total ",
        "kore_modelstore_flush_revisions_total ",
        "kore_modelstore_flush_coalesced_total ",
        "kore_info{",
        "kore_sessions 0",
        "kore_windows 0",
        "kore_blocks 0",
        "kore_clients 0",
        "kore_pty_blocks 0",
    ] {
        assert!(body.contains(needle), "Prometheus scrape missing {needle:?}:\n{body}");
    }
    assert!(
        body.contains(&format!("version=\"{}\"", kore_proto::APP_VERSION)),
        "kore_info missing version: {body}"
    );
    assert!(
        body.contains(&format!("commit=\"{}\"", kore_proto::BUILD_COMMIT)),
        "kore_info missing commit: {body}"
    );
    assert!(body.contains("dirty=\""), "kore_info missing dirty: {body}");

    // UDS with explicit ?token= also succeeds.
    let (status, _, _) = uds_get(&sock_path, &format!("/metrics?token={token}")).await;
    assert_eq!(status, 200);

    // --- 3. JSON scrape shape. ---
    let (status, ct, body) = uds_get(&sock_path, "/metrics?format=json").await;
    assert_eq!(status, 200, "JSON scrape must 200: {body}");
    assert!(ct.starts_with("application/json"), "JSON content-type: {ct}");
    let before: Value = serde_json::from_str(&body).unwrap();
    for key in ["counters", "histograms", "gauges", "info"] {
        assert!(
            before.get(key).is_some_and(Value::is_object),
            "JSON scrape missing object {key:?}: {body}"
        );
    }
    assert_eq!(before["info"]["version"], kore_proto::APP_VERSION);
    assert_eq!(before["info"]["commit"], kore_proto::BUILD_COMMIT);
    assert!(before["info"]["dirty"].is_string());
    assert_eq!(before["gauges"]["kore_sessions"], 0.0);
    assert_eq!(before["gauges"]["kore_windows"], 0.0);
    assert_eq!(before["gauges"]["kore_blocks"], 0.0);
    assert!(before["gauges"]["kore_clients"].is_number());
    assert!(before["gauges"]["kore_pty_blocks"].is_number());

    let eb_hist = &before["histograms"]["kore_eventbus_publish_duration_seconds"];
    assert_eq!(eb_hist["buckets"].as_array().unwrap().len(), 14);
    assert_eq!(eb_hist["buckets"][0]["le"], 0.00005);
    assert!(eb_hist["sum"].is_number());
    assert!(eb_hist["count"].is_u64());
    let flush_hist = &before["histograms"]["kore_modelstore_flush_duration_seconds"];
    assert_eq!(flush_hist["buckets"].as_array().unwrap().len(), 15);
    assert_eq!(flush_hist["buckets"][0]["le"], 0.0001);
    assert_eq!(before["counters"]["kore_modelstore_flushes_total"]["kind"]["sync"], 0);

    let publish_before = before["counters"]["kore_eventbus_publish_total"]
        .as_u64()
        .expect("kore_eventbus_publish_total");
    let flushes_before = sum_labeled(&before["counters"]["kore_modelstore_flushes_total"]["kind"]);
    let mutations_before =
        sum_labeled(&before["counters"]["kore_modelstore_mutations_total"]["kind"]);

    // --- 4. Mutation + event-producing RPCs. ---
    let resp = http
        .post(format!("{base}/api/v2/call/session.create"))
        .bearer_auth(token)
        .json(&json!({ "label": "metrics-e2e" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200, "session.create failed");
    let created: Value = resp.json().await.unwrap();
    let session_id = created["session_id"].as_str().expect("session_id").to_string();

    let resp = http
        .post(format!("{base}/api/v2/call/session.set_label"))
        .bearer_auth(token)
        .json(&json!({ "session_id": session_id, "label": "metrics-renamed" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200, "session.set_label failed");
    let renamed: Value = resp.json().await.unwrap();
    assert!(renamed["revision"].as_u64().is_some(), "set_label response: {renamed}");

    // --- 5. Counters increased and live gauge reflects the new session. ---
    let (status, _, body) = uds_get(&sock_path, "/metrics?format=json").await;
    assert_eq!(status, 200);
    let after: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after["gauges"]["kore_sessions"], 1.0, "kore_sessions must reflect created session");
    let publish_after = after["counters"]["kore_eventbus_publish_total"]
        .as_u64()
        .expect("kore_eventbus_publish_total");
    let flushes_after = sum_labeled(&after["counters"]["kore_modelstore_flushes_total"]["kind"]);
    let mutations_after = sum_labeled(&after["counters"]["kore_modelstore_mutations_total"]["kind"]);
    assert!(
        flushes_after > flushes_before && publish_after > publish_before,
        "expected kore_modelstore_flushes_total and kore_eventbus_publish_total to increase after \
         session.create/set_label (flushes {flushes_before}->{flushes_after}, \
         publish {publish_before}->{publish_after}, mutations {mutations_before}->{mutations_after})"
    );
    assert!(
        mutations_after > mutations_before,
        "expected kore_modelstore_mutations_total to increase ({mutations_before}->{mutations_after})"
    );

    // Prometheus scrape after the mutations reflects the live session gauge too.
    let (status, _, body) = uds_get(&sock_path, "/metrics").await;
    assert_eq!(status, 200);
    assert!(body.contains("kore_sessions 1\n"), "Prometheus gauge not updated:\n{body}");

    uds_task.abort();
}
