//! Custom `rustls` certificate & SPKI SHA-256 pinning verifier for HTTPS and WSS clients.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use kore_proto::endpoint::TlsPin;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::{CertificateError, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_tungstenite::Connector;

/// `rustls` server certificate verifier enforcing an exact SHA-256 leaf cert or SPKI pin
/// in constant time while preserving full TLS 1.2/1.3 handshake signature verification.
#[derive(Debug)]
pub struct PinnedCertVerifier {
    pin: TlsPin,
    provider: Arc<CryptoProvider>,
}

impl PinnedCertVerifier {
    #[allow(deprecated)] // rustls >=0.23.3x deprecates ring::default_provider
    pub fn new(pin: TlsPin) -> Self {
        Self {
            pin,
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        }
    }
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        if self.pin.matches_cert_der(end_entity.as_ref()) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(CertificateError::BadSignature))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Build a `rustls::ClientConfig` pinned strictly to `pin`.
#[allow(deprecated)] // rustls >=0.23.3x deprecates ring::default_provider
pub fn build_pinned_rustls_config(pin: TlsPin) -> Result<rustls::ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("configure rustls client protocol versions")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertVerifier::new(pin)))
        .with_no_client_auth();
    Ok(cfg)
}

/// Build a `reqwest::Client` that uses `pin` when provided, or standard webpki roots otherwise.
pub fn build_http_client(timeout: Duration, pin: Option<TlsPin>) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(timeout)
        .timeout(timeout);
    if let Some(p) = pin {
        let tls_cfg = build_pinned_rustls_config(p)?;
        builder = builder.use_preconfigured_tls(tls_cfg);
    }
    builder.build().context("build HTTP client")
}

/// Build an optional `tokio_tungstenite::Connector` pinned to `pin` for WSS connections.
pub fn build_ws_connector(pin: Option<TlsPin>) -> Result<Option<Connector>> {
    match pin {
        Some(p) => Ok(Some(Connector::Rustls(Arc::new(build_pinned_rustls_config(p)?)))),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_daemon::tls::{generate_self_signed_p256_cert, serve_tls_listener, DaemonTlsIdentity};
    use kore_proto::endpoint::{cert_sha256_fingerprint, spki_sha256_fingerprint};

    #[test]
    fn verifier_accepts_matching_cert_and_spki_pins_and_rejects_mismatch() {
        let (cert_der, _) =
            generate_self_signed_p256_cert("studio.local", &["127.0.0.1".into()]).unwrap();
        let (other_der, _) =
            generate_self_signed_p256_cert("other.local", &["127.0.0.1".into()]).unwrap();

        let cert_pin = TlsPin::parse(&cert_sha256_fingerprint(&cert_der)).unwrap();
        let spki_pin =
            TlsPin::parse(&spki_sha256_fingerprint(&cert_der).unwrap()).unwrap();

        let v_cert = PinnedCertVerifier::new(cert_pin);
        let v_spki = PinnedCertVerifier::new(spki_pin);
        let sname = ServerName::try_from("studio.local").unwrap();
        let now = UnixTime::now();
        let cert_obj = CertificateDer::from(cert_der);
        let other_obj = CertificateDer::from(other_der);

        assert!(v_cert
            .verify_server_cert(&cert_obj, &[], &sname, &[], now)
            .is_ok());
        assert!(v_spki
            .verify_server_cert(&cert_obj, &[], &sname, &[], now)
            .is_ok());
        assert!(v_cert
            .verify_server_cert(&other_obj, &[], &sname, &[], now)
            .is_err());
        assert!(v_spki
            .verify_server_cert(&other_obj, &[], &sname, &[], now)
            .is_err());
    }

    #[tokio::test]
    async fn end_to_end_pinned_https_and_wss_over_self_signed_daemon_tls() {
        use axum::extract::ws::WebSocketUpgrade;
        use axum::response::IntoResponse;
        use axum::routing::get;
        use axum::{Json, Router};
        use futures_util::StreamExt;
        use serde_json::json;

        let dir = std::env::temp_dir().join(format!(
            "kore-tls-e2e-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let tls_id = DaemonTlsIdentity::load_or_create(
            &dir,
            None,
            None,
            "127.0.0.1",
            &["127.0.0.1".into()],
        )
        .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        async fn health() -> impl IntoResponse {
            Json(json!({ "ok": true, "tls": true }))
        }
        async fn ws_echo(ws: WebSocketUpgrade) -> impl IntoResponse {
            ws.on_upgrade(|mut socket| async move {
                let _ = socket
                    .send(axum::extract::ws::Message::Text(
                        r#"{"t":"hello","proto":2}"#.into(),
                    ))
                    .await;
            })
        }

        let app = Router::new()
            .route("/healthz", get(health))
            .route("/ws", get(ws_echo));

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let acceptor = tls_id.acceptor.clone();
        let srv_task = tokio::spawn(async move {
            let _ = serve_tls_listener(listener, acceptor, app, async {
                let _ = rx.await;
            })
            .await;
        });

        // 1. Pinned cert SHA-256 HTTPS GET succeeds
        let cert_pin = TlsPin::parse(&tls_id.cert_fingerprint).unwrap();
        let http = build_http_client(Duration::from_secs(5), Some(cert_pin)).unwrap();
        let resp: serde_json::Value = http
            .get(format!("https://{addr}/healthz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp["ok"], true);

        // 2. Pinned SPKI SHA-256 HTTPS GET also succeeds
        let spki_pin = TlsPin::parse(tls_id.spki_fingerprint.as_deref().unwrap()).unwrap();
        let http_spki = build_http_client(Duration::from_secs(5), Some(spki_pin)).unwrap();
        let resp2: serde_json::Value = http_spki
            .get(format!("https://{addr}/healthz"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(resp2["tls"], true);

        // 3. Pinned WSS WebSocket upgrade succeeds and receives hello frame
        let ws_conn = build_ws_connector(Some(cert_pin)).unwrap();
        let (mut ws_stream, _) = tokio_tungstenite::connect_async_tls_with_config(
            format!("wss://{addr}/ws"),
            None,
            false,
            ws_conn,
        )
        .await
        .expect("pinned WSS handshake");
        let first = ws_stream.next().await.unwrap().unwrap();
        assert!(first.to_text().unwrap().contains("\"hello\""));

        // 4. Wrong pin MUST be rejected!
        let wrong_pin = TlsPin::parse(&format!("sha256:{}", "00".repeat(32))).unwrap();
        let bad_http = build_http_client(Duration::from_secs(5), Some(wrong_pin)).unwrap();
        assert!(bad_http.get(format!("https://{addr}/healthz")).send().await.is_err());

        let _ = tx.send(());
        let _ = srv_task.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn end_to_end_tls_pairing_create_claim_auth_and_replay_rejection() {
        use kore_daemon::server::{build_router, DaemonState};
        use kore_proto::pairing::{KorePairingUri, PairClaimRequest, PairClaimResponse, PairSessionCreateResponse};
        use serde_json::json;

        let dir = std::env::temp_dir().join(format!(
            "kore-pair-tls-e2e-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
        let tls_id = DaemonTlsIdentity::load_or_create(
            &dir,
            None,
            None,
            "127.0.0.1",
            &["127.0.0.1".into()],
        )
        .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let master_token = "master-secret-token-e2e".to_string();

        let pty = std::sync::Arc::new(
            kore_pty::PtyManager::with_shim_binary_for_test(
                "studio-e2e".into(),
                dir.clone(),
                std::path::PathBuf::from("/bin/false"),
            )
            .unwrap(),
        );
        let state: DaemonState = DaemonState::new(
            "studio-e2e".into(),
            "Studio E2E".into(),
            "studio".into(),
            "127.0.0.1".into(),
            addr.port(),
            master_token.clone(),
            None,
            None,
            pty,
            &dir,
        )
        .with_tls_identity(tls_id.cert_fingerprint.clone(), tls_id.spki_fingerprint.clone());
        let app = build_router(state);

        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let acceptor = tls_id.acceptor.clone();
        let srv_task = tokio::spawn(async move {
            let _ = serve_tls_listener(listener, acceptor, app, async {
                let _ = rx.await;
            })
            .await;
        });

        let pin = TlsPin::parse(&tls_id.cert_fingerprint).unwrap();
        let http = build_http_client(Duration::from_secs(5), Some(pin)).unwrap();

        // 1. Authenticated master token creates pairing session
        let created: PairSessionCreateResponse = http
            .post(format!("https://{addr}/api/v2/pair"))
            .bearer_auth(&master_token)
            .json(&json!({ "name": "Studio", "ttl_s": 300 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(created.ok);
        let parsed_uri = KorePairingUri::parse(&created.uri).unwrap();
        assert_eq!(parsed_uri.fp.as_deref(), Some(tls_id.cert_fingerprint.as_str()));

        // 2. Unauthenticated client claims single-use code over pinned HTTPS
        let claimed: PairClaimResponse = http
            .post(format!("https://{addr}/api/v2/pair/claim"))
            .json(&PairClaimRequest {
                code: parsed_uri.code.clone(),
                device_name: Some("Test Client".into()),
                client_kind: Some("cli".into()),
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(claimed.ok);
        assert!(claimed.token.starts_with("kore_c_"));

        // 3. Replaying the same code fails with HTTP 401
        let replay = http
            .post(format!("https://{addr}/api/v2/pair/claim"))
            .json(&PairClaimRequest {
                code: parsed_uri.code.clone(),
                device_name: None,
                client_kind: None,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status().as_u16(), 401);

        // 4. Newly issued scoped client token authenticates GET /api/v2/host over HTTPS
        let host_resp = http
            .get(format!("https://{addr}/api/v2/host"))
            .bearer_auth(&claimed.token)
            .send()
            .await
            .unwrap();
        assert_eq!(host_resp.status().as_u16(), 200);
        let host_json: serde_json::Value = host_resp.json().await.unwrap();
        assert_eq!(host_json["host_id"], "studio-e2e");

        let _ = tx.send(());
        let _ = srv_task.await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
