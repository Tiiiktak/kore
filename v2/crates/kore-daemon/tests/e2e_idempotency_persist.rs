//! End-to-end test for the unified persisted idempotency store:
//! a keyed `session.new_window` REST call is replayed after a graceful daemon
//! stop and restart on the SAME runtime directory within the TTL, returning
//! the original window id without spawning a duplicate window. Also asserts
//! `<runtime_dir>/idempotency.json` exists with mode `0600`.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use kore_daemon::boot::boot_v2_1;
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::fs_sec::ensure_private_dir;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

fn temp_root(tag: &str) -> PathBuf {
    let base = std::env::temp_dir();
    let dir = base.join(format!(
        "kore-idem-persist-{tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    ensure_private_dir(&dir).unwrap();
    dir
}

struct RunningDaemon {
    addr: SocketAddr,
    state: DaemonState,
    handle: JoinHandle<()>,
}

async fn spawn_daemon(
    cfg_dir: &std::path::Path,
    rt_dir: &std::path::Path,
    token: &str,
) -> RunningDaemon {
    let boot = boot_v2_1(
        rt_dir,
        Some(cfg_dir),
        "idem-host".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = DaemonState::new(
        boot.identity.host_id.0.clone(),
        "idem-host".into(),
        "idem-host".into(),
        "127.0.0.1".into(),
        addr.port(),
        token.into(),
        None,
        None,
        boot.pty.clone(),
        rt_dir,
    )
    .with_v2_1(boot.identity, boot.model_store);
    let app = build_router(state.clone());
    let shutdown = state.shutdown_notify.clone();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                shutdown.notified().await;
            })
            .await;
    });
    RunningDaemon {
        addr,
        state,
        handle,
    }
}

async fn stop_daemon(run: RunningDaemon) {
    let _ = run.state.model_store.flush_sync();
    run.state.pty.flush_checkpoints();
    run.state.shutdown_notify.notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), run.handle).await;
    drop(run.state);
}

async fn rest_call(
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
    let status = resp.status().as_u16();
    let value: Value = resp.json().await.unwrap();
    (status, value)
}

#[tokio::test]
async fn e2e_idempotency_persists_window_across_daemon_restart() {
    let root = temp_root("window");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");
    let token = "tok-idem-persist";
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. First daemon: boot, create a keyed window via REST.
    let d1 = spawn_daemon(&cfg, &rt, token).await;
    guard.track(d1.state.pty.clone());
    let base1 = format!("http://{}", d1.addr);
    let sid = d1.state.model_store.snapshot().sessions[0].session_id.clone();
    let key = "persist-new-window-1";
    let req_body = json!({
        "session_id": sid.0,
        "window_label": "persisted",
        "idempotency_key": key,
        "layout": {
            "block": {
                "flavor": "kore.terminal.shell",
                "label": "idem-shell",
                "options": { "command": ["/bin/sh"] }
            }
        }
    });
    let (status, first) = rest_call(&http, &base1, token, "session.new_window", req_body.clone()).await;
    assert_eq!(status, 200, "session.new_window failed: {first}");
    let window_id = first["window_id"].as_str().expect("window_id").to_string();
    let windows_after_first = d1.state.model_store.snapshot().sessions[0].windows.len();
    assert!(windows_after_first >= 1, "new_window must add a window");

    let store_path = rt.join("idempotency.json");
    let meta = std::fs::metadata(&store_path).expect("idempotency.json must exist");
    assert_eq!(
        meta.permissions().mode() & 0o777,
        0o600,
        "idempotency.json must be mode 0600"
    );
    let on_disk: Value =
        serde_json::from_slice(&std::fs::read(&store_path).unwrap()).expect("valid store json");
    let entries = on_disk["entries"].as_array().expect("entries array");
    assert!(
        entries.iter().any(|e| {
            e["key"] == key
                && e["namespace"]
                    .as_str()
                    .is_some_and(|ns| ns.ends_with("|session.new_window"))
        }),
        "expected persisted entry for key {key}, got {entries:?}"
    );

    // 2. Graceful stop, then restart on the SAME runtime dir within TTL.
    stop_daemon(d1).await;

    let d2 = spawn_daemon(&cfg, &rt, token).await;
    guard.track(d2.state.pty.clone());
    let base2 = format!("http://{}", d2.addr);
    let snap_after_restart = d2.state.model_store.snapshot();
    let windows_before = snap_after_restart.sessions[0].windows.len();
    assert_eq!(
        windows_before, windows_after_first,
        "object_model.json must persist the created window across restart"
    );
    assert!(
        snap_after_restart.sessions[0]
            .windows
            .iter()
            .any(|w| w.window_id.0 == window_id),
        "restarted store must contain the created window {window_id}"
    );

    // 3. Repeat the same keyed call: must replay the persisted response.
    let (status2, second) = rest_call(&http, &base2, token, "session.new_window", req_body).await;
    assert_eq!(status2, 200, "replayed session.new_window failed: {second}");
    assert_eq!(
        second["window_id"].as_str(),
        Some(window_id.as_str()),
        "replay after restart must return the original window id"
    );
    assert_eq!(second, first, "replay must return the cached response verbatim");
    let windows_after = d2.state.model_store.snapshot().sessions[0].windows.len();
    assert_eq!(
        windows_after, windows_before,
        "replay must not create a duplicate window"
    );

    let meta2 = std::fs::metadata(&store_path).expect("idempotency.json still present");
    assert_eq!(meta2.permissions().mode() & 0o777, 0o600);

    stop_daemon(d2).await;
}
