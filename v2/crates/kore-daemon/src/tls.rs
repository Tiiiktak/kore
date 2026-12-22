//! Self-signed ECDSA P-256 TLS certificate generation, persistence, SHA-256
//! certificate/SPKI fingerprinting, and HTTPS + WSS listener serving via `tokio-rustls`.

use std::collections::BTreeSet;
use std::future::Future;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use axum::Router;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::Request;
use hyper_util::rt::TokioIo;
use kore_proto::endpoint::{cert_sha256_fingerprint, spki_sha256_fingerprint};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tower::Service;
use tracing::{debug, warn};

/// Loaded or generated daemon TLS server identity and precomputed pins.
#[derive(Clone)]
pub struct DaemonTlsIdentity {
    pub acceptor: TlsAcceptor,
    pub cert_der: Vec<u8>,
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    pub cert_fingerprint: String,
    pub spki_fingerprint: Option<String>,
}

impl DaemonTlsIdentity {
    /// Load explicit `--tls-cert`/`--tls-key` files or load/generate a persistent
    /// self-signed ECDSA P-256 certificate in `<runtime_dir>/tls/{cert,key}.pem`.
    pub fn load_or_create(
        runtime_dir: &Path,
        cert_override: Option<&Path>,
        key_override: Option<&Path>,
        common_name: &str,
        sans: &[String],
    ) -> Result<Self> {
        let (cert_path, key_path, certs_der, key_der) = match (cert_override, key_override) {
            (Some(cp), Some(kp)) => {
                let cert_pem = std::fs::read_to_string(cp)
                    .with_context(|| format!("read TLS cert {}", cp.display()))?;
                let key_pem = std::fs::read_to_string(kp)
                    .with_context(|| format!("read TLS key {}", kp.display()))?;
                let certs = decode_pem_blocks(&cert_pem, "CERTIFICATE")?;
                if certs.is_empty() {
                    return Err(anyhow!("no CERTIFICATE PEM blocks found in {}", cp.display()));
                }
                let key = decode_private_key_pem(&key_pem)
                    .with_context(|| format!("parse private key {}", kp.display()))?;
                (cp.to_path_buf(), kp.to_path_buf(), certs, key)
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(anyhow!("both --tls-cert and --tls-key must be provided together"));
            }
            (None, None) => {
                let tls_dir = runtime_dir.join("tls");
                kore_proto::fs_sec::ensure_private_dir(&tls_dir).with_context(|| {
                    format!("ensure private TLS directory {}", tls_dir.display())
                })?;
                let cp = tls_dir.join("cert.pem");
                let kp = tls_dir.join("key.pem");
                if cp.exists() && kp.exists() {
                    kore_proto::fs_sec::verify_private_file(&kp)
                        .with_context(|| format!("verify TLS key {}", kp.display()))?;
                    let cert_pem = std::fs::read_to_string(&cp)
                        .with_context(|| format!("read TLS cert {}", cp.display()))?;
                    let key_pem = std::fs::read_to_string(&kp)
                        .with_context(|| format!("read TLS key {}", kp.display()))?;
                    let certs = decode_pem_blocks(&cert_pem, "CERTIFICATE")?;
                    if certs.is_empty() {
                        return Err(anyhow!("empty certificate file {}", cp.display()));
                    }
                    let key = decode_private_key_pem(&key_pem)?;
                    (cp, kp, certs, key)
                } else {
                    let (cert_der, pkcs8_der) = generate_self_signed_p256_cert(common_name, sans)?;
                    let cert_pem = encode_pem("CERTIFICATE", &cert_der);
                    let key_pem = encode_pem("PRIVATE KEY", &pkcs8_der);
                    // Write private key atomically with 0600 permissions before writing cert.
                    if kp.exists() {
                        let _ = std::fs::remove_file(&kp);
                    }
                    kore_proto::fs_sec::write_private_file_new(&kp, key_pem.as_bytes())
                        .with_context(|| format!("write TLS key {}", kp.display()))?;
                    if cp.exists() {
                        let _ = std::fs::remove_file(&cp);
                    }
                    kore_proto::fs_sec::write_private_file_new(&cp, cert_pem.as_bytes())
                        .with_context(|| format!("write TLS cert {}", cp.display()))?;
                    (
                        cp,
                        kp,
                        vec![cert_der],
                        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8_der)),
                    )
                }
            }
        };

        let leaf_der = certs_der[0].clone();
        let cert_fingerprint = cert_sha256_fingerprint(&leaf_der);
        let spki_fingerprint = spki_sha256_fingerprint(&leaf_der);

        let cert_chain: Vec<CertificateDer<'static>> =
            certs_der.into_iter().map(CertificateDer::from).collect();
        // rustls >=0.23.3x deprecates ring::default_provider (no post-quantum KX); keep ring until the provider is chosen.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut server_cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("configure TLS protocol versions")?
            .with_no_client_auth()
            .with_single_cert(cert_chain, key_der)
            .context("build rustls ServerConfig")?;
        server_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];

        Ok(Self {
            acceptor: TlsAcceptor::from(Arc::new(server_cfg)),
            cert_der: leaf_der,
            cert_path,
            key_path,
            cert_fingerprint,
            spki_fingerprint,
        })
    }
}

/// Serve an Axum router (HTTP/1.1 + WebSocket upgrades) over a `tokio-rustls` TLS listener.
pub async fn serve_tls_listener(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    app: Router,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _ = &mut shutdown => {
                break;
            }
            accepted = listener.accept() => {
                let (tcp_stream, peer_addr) = match accepted {
                    Ok(pair) => pair,
                    Err(e) => {
                        warn!(error = %e, "TLS TCP accept failed");
                        continue;
                    }
                };
                let _ = tcp_stream.set_nodelay(true);
                let acceptor = acceptor.clone();
                let router = app.clone();
                tokio::spawn(async move {
                    let tls_stream = match acceptor.accept(tcp_stream).await {
                        Ok(s) => s,
                        Err(e) => {
                            debug!(peer = %peer_addr, error = %e, "TLS handshake failed");
                            return;
                        }
                    };
                    let io = TokioIo::new(tls_stream);
                    let svc = service_fn(move |mut req: Request<Incoming>| {
                        req.extensions_mut().insert(axum::extract::ConnectInfo(peer_addr));
                        let mut app = router.clone();
                        async move { app.call(req).await }
                    });
                    if let Err(e) = hyper::server::conn::http1::Builder::new()
                        .serve_connection(io, svc)
                        .with_upgrades()
                        .await
                    {
                        let msg = e.to_string();
                        if !msg.contains("connection closed") && !msg.contains("unexpected eof") {
                            debug!(peer = %peer_addr, error = %e, "HTTPS/WSS connection closed");
                        }
                    }
                });
            }
        }
    }
    Ok(())
}

/// Generate a pure-Rust RFC 5280 X.509 v3 self-signed ECDSA P-256 certificate and PKCS#8 private key.
pub fn generate_self_signed_p256_cert(
    common_name: &str,
    extra_sans: &[String],
) -> Result<(Vec<u8>, Vec<u8>)> {
    let rng = SystemRandom::new();
    let pkcs8_doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
        .map_err(|_| anyhow!("generate ECDSA P-256 keypair"))?;
    let pkcs8_der = pkcs8_doc.as_ref().to_vec();
    let keypair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &pkcs8_der, &rng)
        .map_err(|_| anyhow!("parse generated ECDSA P-256 keypair"))?;

    let mut serial = [0u8; 16];
    rng.fill(&mut serial)
        .map_err(|_| anyhow!("generate certificate serial"))?;
    // Strictly positive, non-zero MSB avoids DER sign-extension padding issues.
    serial[0] = (serial[0] & 0x7F) | 0x01;

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_735_689_600);
    let not_before = now_secs.saturating_sub(300);
    let not_after = now_secs.saturating_add(365 * 86_400);

    let cn = common_name.trim();
    let cn = if cn.is_empty() { "kore-daemon" } else { cn };

    // OIDs:
    // ecdsa-with-SHA256: 1.2.840.10045.4.3.2
    let oid_ecdsa_sha256 = der_oid(&[1, 2, 840, 10045, 4, 3, 2]);
    let sig_alg = der_sequence(&oid_ecdsa_sha256);

    // Name: O=Kore, CN=<cn>
    let rdn_o = der_set(&der_sequence(&concat_slices(&[
        &der_oid(&[2, 5, 4, 10]),
        &der_utf8_string("Kore"),
    ])));
    let rdn_cn = der_set(&der_sequence(&concat_slices(&[
        &der_oid(&[2, 5, 4, 3]),
        &der_utf8_string(cn),
    ])));
    let name = der_sequence(&concat_slices(&[&rdn_o, &rdn_cn]));

    // Validity
    let validity = der_sequence(&concat_slices(&[
        &der_time(not_before),
        &der_time(not_after),
    ]));

    // SubjectPublicKeyInfo: id-ecPublicKey (1.2.840.10045.2.1) + prime256v1 (1.2.840.10045.3.1.7)
    let pub_alg = der_sequence(&concat_slices(&[
        &der_oid(&[1, 2, 840, 10045, 2, 1]),
        &der_oid(&[1, 2, 840, 10045, 3, 1, 7]),
    ]));
    let spki = der_sequence(&concat_slices(&[
        &pub_alg,
        &der_bit_string(keypair.public_key().as_ref()),
    ]));

    // Extensions: BasicConstraints, KeyUsage, ExtendedKeyUsage, SubjectAltName
    let ext_bc = der_extension(&[2, 5, 29, 19], true, &der_sequence(&[]));
    // KeyUsage: digitalSignature (bit 0 -> 0x80 with 7 unused bits)
    let ext_ku = der_extension(&[2, 5, 29, 15], true, &der_tlv(0x03, &[0x07, 0x80]));
    // EKU: id-kp-serverAuth (1.3.6.1.5.5.7.3.1)
    let ext_eku = der_extension(
        &[2, 5, 29, 37],
        false,
        &der_sequence(&der_oid(&[1, 3, 6, 1, 5, 5, 7, 3, 1])),
    );

    let mut san_set: BTreeSet<String> = BTreeSet::new();
    san_set.insert("localhost".into());
    san_set.insert("127.0.0.1".into());
    san_set.insert("::1".into());
    if !cn.contains(' ') && cn.is_ascii() {
        san_set.insert(cn.to_string());
    }
    for s in extra_sans {
        let trimmed = s.trim();
        if !trimmed.is_empty() && trimmed.is_ascii() {
            san_set.insert(trimmed.to_string());
        }
    }
    let mut san_entries = Vec::new();
    for entry in &san_set {
        if let Ok(ip) = entry.parse::<IpAddr>() {
            match ip {
                IpAddr::V4(v4) => san_entries.extend(der_tlv(0x87, &v4.octets())),
                IpAddr::V6(v6) => san_entries.extend(der_tlv(0x87, &v6.octets())),
            }
        } else {
            san_entries.extend(der_tlv(0x82, entry.as_bytes()));
        }
    }
    let ext_san = der_extension(&[2, 5, 29, 17], false, &der_sequence(&san_entries));
    let extensions = der_tlv(
        0xA3,
        &der_sequence(&concat_slices(&[&ext_bc, &ext_ku, &ext_eku, &ext_san])),
    );

    // TBSCertificate
    let version = der_tlv(0xA0, &der_tlv(0x02, &[0x02])); // v3
    let serial_tlv = der_tlv(0x02, &serial);
    let tbs = der_sequence(&concat_slices(&[
        &version,
        &serial_tlv,
        &sig_alg,
        &name,
        &validity,
        &name,
        &spki,
        &extensions,
    ]));

    let sig = keypair
        .sign(&rng, &tbs)
        .map_err(|_| anyhow!("sign self-signed TLS certificate"))?;
    let cert_der = der_sequence(&concat_slices(&[
        &tbs,
        &sig_alg,
        &der_bit_string(sig.as_ref()),
    ]));

    Ok((cert_der, pkcs8_der))
}

fn der_extension(oid: &[u32], critical: bool, value_der: &[u8]) -> Vec<u8> {
    let mut inner = der_oid(oid);
    if critical {
        inner.extend(der_tlv(0x01, &[0xFF]));
    }
    inner.extend(der_tlv(0x04, value_der));
    der_sequence(&inner)
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + 5);
    out.push(tag);
    let len = value.len();
    if len < 128 {
        out.push(len as u8);
    } else if len <= 0xFF {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xFFFF {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xFF) as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
    }
    out.extend_from_slice(value);
    out
}

fn der_sequence(content: &[u8]) -> Vec<u8> {
    der_tlv(0x30, content)
}

fn der_set(content: &[u8]) -> Vec<u8> {
    der_tlv(0x31, content)
}

fn der_utf8_string(s: &str) -> Vec<u8> {
    der_tlv(0x0C, s.as_bytes())
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(bytes.len() + 1);
    v.push(0x00); // 0 unused bits
    v.extend_from_slice(bytes);
    der_tlv(0x03, &v)
}

fn der_oid(arcs: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    body.push((arcs[0] * 40 + arcs[1]) as u8);
    for &arc in &arcs[2..] {
        if arc < 128 {
            body.push(arc as u8);
        } else {
            let mut tmp = Vec::new();
            let mut v = arc;
            tmp.push((v & 0x7F) as u8);
            v >>= 7;
            while v > 0 {
                tmp.push(((v & 0x7F) as u8) | 0x80);
                v >>= 7;
            }
            tmp.reverse();
            body.extend(tmp);
        }
    }
    der_tlv(0x06, &body)
}

fn der_time(unix_secs: u64) -> Vec<u8> {
    let days = (unix_secs / 86_400) as i64;
    let sod = unix_secs % 86_400;
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    let (year, month, day) = civil_from_days(days);
    if (1950..=2049).contains(&year) {
        let s = format!(
            "{:02}{:02}{:02}{:02}{:02}{:02}Z",
            year % 100,
            month,
            day,
            hh,
            mm,
            ss
        );
        der_tlv(0x17, s.as_bytes()) // UTCTime
    } else {
        let s = format!(
            "{:04}{:02}{:02}{:02}{:02}{:02}Z",
            year, month, day, hh, mm, ss
        );
        der_tlv(0x18, s.as_bytes()) // GeneralizedTime
    }
}

/// Howard Hinnant's civil calendar algorithm converting days since 1970-01-01 to (Y, M, D).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn concat_slices(slices: &[&[u8]]) -> Vec<u8> {
    let total: usize = slices.iter().map(|s| s.len()).sum();
    let mut out = Vec::with_capacity(total);
    for s in slices {
        out.extend_from_slice(s);
    }
    out
}

pub fn encode_pem(label: &str, der: &[u8]) -> String {
    let b64 = B64.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

pub fn decode_pem_blocks(pem: &str, label: &str) -> Result<Vec<Vec<u8>>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut in_block = false;
    let mut b64_buf = String::new();
    for line in pem.lines() {
        let trimmed = line.trim();
        if trimmed == begin {
            in_block = true;
            b64_buf.clear();
        } else if trimmed == end && in_block {
            in_block = false;
            let der = B64
                .decode(b64_buf.as_bytes())
                .with_context(|| format!("decode PEM base64 for {label}"))?;
            out.push(der);
        } else if in_block {
            b64_buf.push_str(trimmed);
        }
    }
    Ok(out)
}

fn decode_private_key_pem(pem: &str) -> Result<PrivateKeyDer<'static>> {
    if let Ok(blocks) = decode_pem_blocks(pem, "PRIVATE KEY") {
        if let Some(der) = blocks.into_iter().next() {
            return Ok(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der)));
        }
    }
    if let Ok(blocks) = decode_pem_blocks(pem, "EC PRIVATE KEY") {
        if let Some(der) = blocks.into_iter().next() {
            return Ok(PrivateKeyDer::Sec1(rustls_pki_types::PrivateSec1KeyDer::from(der)));
        }
    }
    if let Ok(blocks) = decode_pem_blocks(pem, "RSA PRIVATE KEY") {
        if let Some(der) = blocks.into_iter().next() {
            return Ok(PrivateKeyDer::Pkcs1(rustls_pki_types::PrivatePkcs1KeyDer::from(der)));
        }
    }
    Err(anyhow!(
        "no supported PRIVATE KEY / EC PRIVATE KEY / RSA PRIVATE KEY PEM block found"
    ))
}

/// Custom `rustls` server certificate verifier enforcing an exact SHA-256 leaf cert or SPKI pin.
#[derive(Debug)]
struct DaemonPinnedCertVerifier {
    pin: kore_proto::endpoint::TlsPin,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl DaemonPinnedCertVerifier {
    #[allow(deprecated)]
    fn new(pin: kore_proto::endpoint::TlsPin) -> Self {
        Self {
            pin,
            provider: Arc::new(rustls::crypto::ring::default_provider()),
        }
    }
}

impl rustls::client::danger::ServerCertVerifier for DaemonPinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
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
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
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
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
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

/// Build a `tokio_tungstenite::Connector` pinned to `pin` for outbound WSS connections (e.g. `kore-relay`).
#[allow(deprecated)]
pub fn build_pinned_ws_connector(
    pin: kore_proto::endpoint::TlsPin,
) -> Result<tokio_tungstenite::Connector> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .context("configure rustls client protocol versions")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(DaemonPinnedCertVerifier::new(pin)))
        .with_no_client_auth();
    Ok(tokio_tungstenite::Connector::Rustls(Arc::new(cfg)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::endpoint::TlsPin;

    #[test]
    fn generates_persists_and_reloads_valid_p256_tls_identity() {
        let dir = std::env::temp_dir().join(format!(
            "kore-tls-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        let sans = vec!["192.0.2.10".to_string(), "studio.local".to_string()];
        let id1 = DaemonTlsIdentity::load_or_create(&dir, None, None, "studio", &sans)
            .expect("generate tls identity");
        assert!(id1.cert_fingerprint.starts_with("sha256:"));
        let spki_fp = id1.spki_fingerprint.clone().expect("spki fingerprint");
        assert!(spki_fp.starts_with("spki-sha256:"));
        assert!(TlsPin::parse(&id1.cert_fingerprint)
            .unwrap()
            .matches_cert_der(&id1.cert_der));
        assert!(TlsPin::parse(&spki_fp).unwrap().matches_cert_der(&id1.cert_der));

        // Reloading from the same runtime_dir returns the identical persisted cert & fingerprint.
        let id2 = DaemonTlsIdentity::load_or_create(&dir, None, None, "studio", &sans)
            .expect("reload tls identity");
        assert_eq!(id1.cert_fingerprint, id2.cert_fingerprint);
        assert_eq!(id1.spki_fingerprint, id2.spki_fingerprint);
        assert_eq!(id1.cert_der, id2.cert_der);

        // If system openssl is available, verify it parses the generated X.509 v3 cert cleanly.
        if let Ok(out) = std::process::Command::new("openssl")
            .args(["x509", "-in"])
            .arg(&id1.cert_path)
            .args(["-noout", "-text"])
            .output()
        {
            assert!(
                out.status.success(),
                "openssl x509 rejected generated cert: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let txt = String::from_utf8_lossy(&out.stdout);
            assert!(txt.contains("studio.local"), "missing DNS SAN: {txt}");
            assert!(txt.contains("192.0.2.10"), "missing IP SAN: {txt}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
