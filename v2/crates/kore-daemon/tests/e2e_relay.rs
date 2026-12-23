//! End-to-end integration tests for production `kore-relay` + `relay://` / `relay+tls://`:
//! - TLS-enabled `kore-relay` with ECDSA P-256 cert & `--fp` pinning on `relay_client.rs`
//! - Per-host client authentication (shared relay token MUST NOT bypass host daemon auth)
//! - Multiplexed HTTP RPC tunneling (`/api/relay/:host_id/api/v2/call/*`)
//! - Multiplexed WebSocket v2 (`hello -> welcome` + RPC over `/ws/client/:host_id`)
//! - Clean `OP_CLIENT_CLOSE` propagation (zero zombie sockets)

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use kore_daemon::boot::boot_v2_1;
use kore_daemon::server::DaemonState;
use kore_daemon::tls::{build_pinned_ws_connector, serve_tls_listener, DaemonTlsIdentity};
use kore_proto::endpoint::{KoreEndpointSpec, TlsPin};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn short_temp_dir(tag: &str) -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let d = base.join(format!("kr-{tag}-{}", &Uuid::new_v4().simple().to_string()[..8]));
    std::fs::create_dir_all(&d).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    d
}

fn build_pinned_reqwest(pin: TlsPin) -> reqwest::Client {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    // Reuse a minimal pinned rustls config via tokio_tungstenite's connector -> reqwest client
    // by testing pinned TLS through our custom verifier helper.
    #[derive(Debug)]
    struct TestPinVerifier {
        pin: TlsPin,
        provider: Arc<rustls::crypto::CryptoProvider>,
    }
    impl rustls::client::danger::ServerCertVerifier for TestPinVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &rustls_pki_types::CertificateDer<'_>,
            _: &[rustls_pki_types::CertificateDer<'_>],
            _: &rustls_pki_types::ServerName<'_>,
            _: &[u8],
            _: rustls_pki_types::UnixTime,
        ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
            if self.pin.matches_cert_der(end_entity.as_ref()) {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::BadSignature,
                ))
            }
        }
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &rustls_pki_types::CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls12_signature(
                message,
                cert,
                dss,
                &self.provider.signature_verification_algorithms,
            )
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &rustls_pki_types::CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            rustls::crypto::verify_tls13_signature(
                message,
                cert,
                dss,
                &self.provider.signature_verification_algorithms,
            )
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.provider
                .signature_verification_algorithms
                .supported_schemes()
        }
    }

    let cfg = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(TestPinVerifier { pin, provider }))
        .with_no_client_auth();

    reqwest::Client::builder()
        .no_proxy()
        .use_preconfigured_tls(cfg)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

#[tokio::test]
async fn e2e_relay_tls_pinned_http_rpc_ws_hello_per_host_auth_and_close() {
    let relay_token = "relay-edge-secret-token";
    let host_token = "host-a-private-secret-token";

    // 1. Spin up a real TLS-enabled kore-relay with self-signed ECDSA P-256 cert.
    let relay_dir = short_temp_dir("relay");
    let tls_id = DaemonTlsIdentity::load_or_create(
        &relay_dir,
        None,
        None,
        "127.0.0.1",
        &["127.0.0.1".into(), "localhost".into()],
    )
    .expect("generate relay TLS cert");
    let relay_fp = tls_id.cert_fingerprint.clone();
    let relay_pin = TlsPin::parse(&relay_fp).unwrap();

    let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_port = relay_listener.local_addr().unwrap().port();
    let relay_state = kore_relay::RelayState::new(relay_token.into())
        .with_tls_fingerprint(relay_fp.clone());
    let relay_app = kore_relay::build_router(relay_state.clone());
    let (relay_stop_tx, relay_stop_rx) = tokio::sync::oneshot::channel::<()>();
    let acceptor = tls_id.acceptor.clone();
    let relay_task = tokio::spawn(async move {
        let _ = serve_tls_listener(relay_listener, acceptor, relay_app, async {
            let _ = relay_stop_rx.await;
        })
        .await;
    });

    // 2. Spin up a real kore-daemon (with DIFFERENT per-host token!) connected outbound to kore-relay via pinned WSS.
    let daemon_dir = short_temp_dir("daemon");
    let mut guard = common::TestRuntimeGuard::new(daemon_dir.clone());
    let boot = boot_v2_1(
        &daemon_dir,
        None,
        "host-a".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await
    .unwrap();
    guard.track(Arc::clone(&boot.pty));

    let daemon_state = DaemonState::new(
        "host-a".into(),
        "Host A".into(),
        "host-a".into(),
        "127.0.0.1".into(),
        0,
        host_token.into(),
        Some(format!("https://127.0.0.1:{relay_port}")),
        Some(relay_token.into()),
        Arc::clone(&boot.pty),
        &daemon_dir,
    )
    .with_v2_1(boot.identity, boot.model_store);
    let _bridge = daemon_state.spawn_global_event_bridge();
    {
        let mut rc = daemon_state.relay.lock().unwrap();
        rc.set_tls_fp(Some(relay_fp.clone()));
        rc.start(
            daemon_state.clone(),
            Some(format!("https://127.0.0.1:{relay_port}")),
            Some(relay_token.into()),
        )
        .unwrap();
    }

    // Parse the relay+tls:// endpoint URI using KoreEndpointSpec to validate end-to-end URI wiring.
    let relay_uri = format!("relay+tls://127.0.0.1:{relay_port}/host-a?fp={relay_fp}");
    let KoreEndpointSpec::Relay(relay_ep) = KoreEndpointSpec::parse(&relay_uri).unwrap() else {
        panic!("expected Relay endpoint");
    };
    let http = build_pinned_reqwest(relay_pin);

    // Wait for daemon outbound tunnel to register on relay.
    let mut online = false;
    for _ in 0..50 {
        let resp = http
            .get(format!("{}/api/hosts", relay_ep.relay_http_base_url()))
            .bearer_auth(relay_token)
            .send()
            .await
            .unwrap();
        if resp.status().is_success() {
            let v: Value = resp.json().await.unwrap();
            if v["hosts"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|h| h["host_id"] == "host-a"))
            {
                online = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(online, "daemon failed to register on TLS kore-relay");

    // Verify /health reports TLS + fingerprint.
    let health: Value = http
        .get(format!("{}/health", relay_ep.relay_http_base_url()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["tls"], true);
    assert_eq!(health["tls_fingerprint"], relay_fp);

    // 3. PER-HOST AUTH ON HTTP RPC TUNNEL: shared relay token MUST return 401!
    let rpc_base = relay_ep.rpc_base_url();
    let bad_rpc = http
        .post(format!("{rpc_base}/api/v2/call/server.version"))
        .bearer_auth(relay_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bad_rpc.status().as_u16(),
        401,
        "shared relay token must NOT bypass per-host daemon auth on HTTP RPC"
    );

    // 4. VALID HOST TOKEN ON HTTP RPC TUNNEL: server.version + session.create + session.list succeed!
    let ver_resp = http
        .post(format!("{rpc_base}/api/v2/call/server.version"))
        .bearer_auth(host_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(ver_resp.status().as_u16(), 200);
    let ver: Value = ver_resp.json().await.unwrap();
    assert_eq!(ver["rex_version"], kore_proto::APP_VERSION);

    let create_resp = http
        .post(format!("{rpc_base}/api/v2/call/session.create"))
        .bearer_auth(host_token)
        .json(&json!({
            "label": "relayed-session",
            "initial_windows": [{
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "options": { "command": ["/bin/sh"] }
                    }
                }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status().as_u16(), 200);
    let created: Value = create_resp.json().await.unwrap();
    let sid = created["session_id"].as_str().unwrap().to_string();

    // 5. PER-HOST AUTH + OP_CLIENT_CLOSE ON WS TUNNEL:
    //    (a) Missing credentials rejected at HTTP upgrade (401).
    let ws_conn = Some(build_pinned_ws_connector(relay_pin).unwrap());
    let no_auth_ws = tokio_tungstenite::connect_async_tls_with_config(
        relay_ep.ws_client_url(),
        None,
        false,
        ws_conn.clone(),
    )
    .await;
    assert!(no_auth_ws.is_err(), "WS without credentials must fail handshake");

    //    (b) Shared relay token (wrong host token!) -> daemon sends OP_CLIENT_CLOSE(4401)
    //        and relay closes the client WS cleanly (zero zombie sockets!).
    let (mut bad_ws, _) = tokio_tungstenite::connect_async_tls_with_config(
        format!("{}?token={relay_token}", relay_ep.ws_client_url()),
        None,
        false,
        ws_conn.clone(),
    )
    .await
    .expect("relay accepts upgrade before daemon verifies per-host auth");
    let close_msg = tokio::time::timeout(Duration::from_secs(3), bad_ws.next())
        .await
        .expect("relay must close unauthorized client promptly via OP_CLIENT_CLOSE");
    match close_msg {
        Some(Ok(WsMsg::Close(Some(cf)))) => {
            assert_eq!(u16::from(cf.code), 4401, "expected 4401 unauthorized close code");
        }
        Some(Ok(WsMsg::Close(None))) | None => {}
        other => panic!("expected clean WS close for wrong host token, got {other:?}"),
    }

    //    (c) Valid host token -> full v2.1 hello -> welcome + session.list over relayed WS!
    let (mut ws, _) = tokio_tungstenite::connect_async_tls_with_config(
        format!("{}?token={host_token}", relay_ep.ws_client_url()),
        None,
        false,
        ws_conn,
    )
    .await
    .expect("relayed pinned WSS connect");

    ws.send(WsMsg::Text(
        json!({
            "t": "hello",
            "api_revision": kore_proto::object_model::KORE_API_REVISION,
            "api_min_revision": kore_proto::object_model::KORE_API_MIN_REVISION,
            "client": {
                "kind": "cli",
                "platform": "test",
                "name": "relay-e2e",
                "version": "2.1.0"
            },
            "features": []
        })
        .to_string(),
    ))
    .await
    .unwrap();

    let welcome = loop {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("welcome timeout")
            .unwrap()
            .unwrap();
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["t"] == "welcome" {
                break v;
            }
        }
    };
    assert!(
        welcome["client"]["id"].is_string(),
        "expected welcome.client.id: {welcome}"
    );

    ws.send(WsMsg::Text(
        json!({
            "t": "request",
            "id": "rel-who-1",
            "method": "server.whoami",
            "payload": {}
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let who_resp = loop {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("server.whoami timeout")
            .unwrap()
            .unwrap();
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["t"] == "response" && v["id"] == "rel-who-1" {
                break v;
            }
        }
    };
    assert_eq!(who_resp["payload"]["principal"]["transport"], "relay");

    ws.send(WsMsg::Text(
        json!({
            "t": "request",
            "id": "rel-ls-1",
            "method": "session.list",
            "payload": {}
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let ls_resp = loop {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("session.list timeout")
            .unwrap()
            .unwrap();
        if let WsMsg::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["t"] == "response" && v["id"] == "rel-ls-1" {
                break v;
            }
        }
    };
    assert!(ls_resp["error"].is_null(), "relayed session.list error: {ls_resp}");
    assert!(
        ls_resp["payload"]["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["session_id"] == sid),
        "relayed WS session.list must see HTTP-relayed session {sid}: {ls_resp}"
    );

    // 6. Wrong TLS pin MUST be rejected!
    let wrong_pin = TlsPin::parse(&format!("sha256:{}", "00".repeat(32))).unwrap();
    let bad_http = build_pinned_reqwest(wrong_pin);
    assert!(
        bad_http
            .get(format!("{}/health", relay_ep.relay_http_base_url()))
            .send()
            .await
            .is_err(),
        "wrong TLS pin must be rejected"
    );

    // Clean shutdown
    daemon_state.relay.lock().unwrap().stop();
    let _ = relay_stop_tx.send(());
    let _ = relay_task.await;
    let _ = std::fs::remove_dir_all(&relay_dir);
}
