//! Unified multi-transport endpoint specification and TLS certificate/SPKI pinning.
//!
//! Supported transports:
//! - `unix:///path/to/daemon.sock`
//! - `http://host[:port][/prefix]` & `https://host[:port][/prefix][?fp=sha256:...]`
//! - `ws://` & `wss://` (normalized to HTTP/HTTPS transport spec)
//! - `ssh://[user@]host[:port][?socket=...&port=...&identity=...]`
//! - `mosh://[user@]host[:port][?udp_port=...&ssh_port=...&block=...]`
//! - `relay://host[:port]/host_id` & `relay+tls://host[:port]/host_id[?fp=sha256:...]`
//!   (also accepts `?host=<host_id>`)

use std::fmt;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum EndpointError {
    #[error("endpoint must not be empty")]
    Empty,
    #[error("endpoint contains control characters")]
    ControlChars,
    #[error("unsupported transport scheme: {0}")]
    UnsupportedScheme(String),
    #[error("invalid endpoint authority: {0}")]
    InvalidAuthority(String),
    #[error("invalid port: {0}")]
    InvalidPort(String),
    #[error("invalid unix socket path: {0}")]
    InvalidUnixPath(String),
    #[error("invalid query parameter '{0}': {1}")]
    InvalidQueryParam(String, String),
    #[error("invalid TLS fingerprint: {0}")]
    InvalidFingerprint(String),
    #[error("embedded credentials are not allowed in HTTP(S) endpoints")]
    EmbeddedCredentials,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    Unix,
    Http,
    Https,
    Ssh,
    Mosh,
    Relay,
}

impl TransportKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Unix => "unix",
            Self::Http => "http",
            Self::Https => "https",
            Self::Ssh => "ssh",
            Self::Mosh => "mosh",
            Self::Relay => "relay",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "unix" | "uds" => Some(Self::Unix),
            "http" | "ws" => Some(Self::Http),
            "https" | "wss" | "tls" => Some(Self::Https),
            "ssh" => Some(Self::Ssh),
            "mosh" => Some(Self::Mosh),
            "relay" | "relay+tls" => Some(Self::Relay),
            _ => None,
        }
    }
}

impl fmt::Display for TransportKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// SHA-256 TLS pin matching either the leaf X.509 certificate DER (`sha256:<hex>`)
/// or the leaf certificate's SubjectPublicKeyInfo DER (`spki-sha256:<hex>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TlsPin {
    CertSha256([u8; 32]),
    SpkiSha256([u8; 32]),
}

impl TlsPin {
    /// Parse a fingerprint string in any of the forms:
    /// - `sha256:<64-hex>` (or colon-separated `sha256:aa:bb:...`)
    /// - `spki-sha256:<64-hex>` (or colon-separated)
    /// - `<64-hex>` (defaults to `CertSha256`)
    pub fn parse(raw: &str) -> Result<Self, EndpointError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(EndpointError::InvalidFingerprint("empty fingerprint".into()));
        }
        let lower = trimmed.to_ascii_lowercase();
        let (is_spki, hex_part) = if let Some(rest) = lower.strip_prefix("spki-sha256:") {
            (true, rest)
        } else if let Some(rest) = lower.strip_prefix("sha256:") {
            (false, rest)
        } else if lower.contains(':') && !is_colon_hex(&lower) {
            return Err(EndpointError::InvalidFingerprint(format!(
                "unsupported pin algorithm prefix in '{trimmed}'"
            )));
        } else {
            (false, lower.as_str())
        };

        let digest = decode_sha256_hex(hex_part)?;
        if is_spki {
            Ok(Self::SpkiSha256(digest))
        } else {
            Ok(Self::CertSha256(digest))
        }
    }

    pub fn canonical(&self) -> String {
        match self {
            Self::CertSha256(b) => format!("sha256:{}", encode_hex_lower(b)),
            Self::SpkiSha256(b) => format!("spki-sha256:{}", encode_hex_lower(b)),
        }
    }

    pub fn bytes(&self) -> &[u8; 32] {
        match self {
            Self::CertSha256(b) | Self::SpkiSha256(b) => b,
        }
    }

    /// Constant-time check against a DER-encoded X.509 leaf certificate.
    pub fn matches_cert_der(&self, cert_der: &[u8]) -> bool {
        match self {
            Self::CertSha256(expected) => {
                let actual = Sha256::digest(cert_der);
                actual.as_slice().ct_eq(expected.as_slice()).into()
            }
            Self::SpkiSha256(expected) => {
                let Some(spki) = extract_x509_spki_der(cert_der) else {
                    return false;
                };
                let actual = Sha256::digest(spki);
                actual.as_slice().ct_eq(expected.as_slice()).into()
            }
        }
    }
}

impl fmt::Display for TlsPin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// Normalize a TLS fingerprint string to canonical `sha256:<64hex>` or `spki-sha256:<64hex>`.
pub fn normalize_tls_fingerprint(raw: &str) -> Result<String, EndpointError> {
    Ok(TlsPin::parse(raw)?.canonical())
}

/// Compute canonical `sha256:<64hex>` pin for a DER-encoded X.509 certificate.
pub fn cert_sha256_fingerprint(cert_der: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(cert_der).into();
    TlsPin::CertSha256(digest).canonical()
}

/// Compute canonical `spki-sha256:<64hex>` pin for a DER-encoded X.509 certificate.
pub fn spki_sha256_fingerprint(cert_der: &[u8]) -> Option<String> {
    let spki = extract_x509_spki_der(cert_der)?;
    let digest: [u8; 32] = Sha256::digest(spki).into();
    Some(TlsPin::SpkiSha256(digest).canonical())
}

/// Extract the raw DER-encoded SubjectPublicKeyInfo (including its SEQUENCE tag+length)
/// from a DER-encoded X.509 certificate per RFC 5280 §4.1.
pub fn extract_x509_spki_der(cert_der: &[u8]) -> Option<&[u8]> {
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
    let (cert_body, _) = read_der_tlv(cert_der, 0x30)?;
    // TBSCertificate ::= SEQUENCE { [0] version OPTIONAL, serialNumber, signature, issuer, validity, subject, subjectPublicKeyInfo, ... }
    let (mut tbs, _) = read_der_tlv(cert_body, 0x30)?;

    // Optional [0] EXPLICIT Version (tag 0xA0)
    if tbs.first() == Some(&0xA0) {
        let (_, rest) = read_der_tlv_any(tbs)?;
        tbs = rest;
    }
    // 1. serialNumber (INTEGER 0x02)
    let (_, tbs) = read_der_tlv(tbs, 0x02)?;
    // 2. signature AlgorithmIdentifier (SEQUENCE 0x30)
    let (_, tbs) = read_der_tlv(tbs, 0x30)?;
    // 3. issuer Name (SEQUENCE 0x30)
    let (_, tbs) = read_der_tlv(tbs, 0x30)?;
    // 4. validity Validity (SEQUENCE 0x30)
    let (_, tbs) = read_der_tlv(tbs, 0x30)?;
    // 5. subject Name (SEQUENCE 0x30)
    let (_, tbs) = read_der_tlv(tbs, 0x30)?;
    // 6. subjectPublicKeyInfo SubjectPublicKeyInfo (SEQUENCE 0x30)
    let (spki_tlv, _) = read_der_tlv_whole(tbs, 0x30)?;
    Some(spki_tlv)
}

fn read_der_tlv(input: &[u8], expected_tag: u8) -> Option<(&[u8], &[u8])> {
    if *input.first()? != expected_tag {
        return None;
    }
    let (len, header_len) = read_der_len(&input[1..])?;
    let total = 1usize.checked_add(header_len)?.checked_add(len)?;
    if input.len() < total {
        return None;
    }
    Some((&input[1 + header_len..total], &input[total..]))
}

fn read_der_tlv_whole(input: &[u8], expected_tag: u8) -> Option<(&[u8], &[u8])> {
    if *input.first()? != expected_tag {
        return None;
    }
    let (len, header_len) = read_der_len(&input[1..])?;
    let total = 1usize.checked_add(header_len)?.checked_add(len)?;
    if input.len() < total {
        return None;
    }
    Some((&input[..total], &input[total..]))
}

fn read_der_tlv_any(input: &[u8]) -> Option<(&[u8], &[u8])> {
    if input.is_empty() {
        return None;
    }
    let (len, header_len) = read_der_len(&input[1..])?;
    let total = 1usize.checked_add(header_len)?.checked_add(len)?;
    if input.len() < total {
        return None;
    }
    Some((&input[1 + header_len..total], &input[total..]))
}

fn read_der_len(input: &[u8]) -> Option<(usize, usize)> {
    let first = *input.first()?;
    if first & 0x80 == 0 {
        return Some((first as usize, 1));
    }
    let num_octets = (first & 0x7F) as usize;
    if num_octets == 0 || num_octets > std::mem::size_of::<usize>() || input.len() < 1 + num_octets {
        return None;
    }
    let mut len: usize = 0;
    for &b in &input[1..1 + num_octets] {
        len = (len << 8) | (b as usize);
    }
    Some((len, 1 + num_octets))
}

fn is_colon_hex(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 32 && parts.iter().all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn decode_sha256_hex(raw: &str) -> Result<[u8; 32], EndpointError> {
    let cleaned: String = raw.chars().filter(|&c| c != ':' && c != '-').collect();
    if cleaned.len() != 64 {
        return Err(EndpointError::InvalidFingerprint(format!(
            "expected 64 hex chars (SHA-256), got {}",
            cleaned.len()
        )));
    }
    let mut out = [0u8; 32];
    let bytes = cleaned.as_bytes();
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2]).ok_or_else(|| {
            EndpointError::InvalidFingerprint("non-hex character in fingerprint".into())
        })?;
        let lo = hex_nibble(bytes[i * 2 + 1]).ok_or_else(|| {
            EndpointError::InvalidFingerprint("non-hex character in fingerprint".into())
        })?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpEndpoint {
    pub tls: bool,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
}

impl HttpEndpoint {
    /// Return base HTTP(S) URL without any query parameters or trailing slash.
    pub fn base_url(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        let host_fmt = format_host_for_url(&self.host);
        let mut out = match self.port {
            Some(p) => format!("{scheme}://{host_fmt}:{p}"),
            None => format!("{scheme}://{host_fmt}"),
        };
        if !self.base_path.is_empty() {
            out.push_str(&self.base_path);
        }
        out
    }

    /// Return WebSocket URL (`ws://` or `wss://`) including base path.
    pub fn ws_base_url(&self) -> String {
        let scheme = if self.tls { "wss" } else { "ws" };
        let host_fmt = format_host_for_url(&self.host);
        let mut out = match self.port {
            Some(p) => format!("{scheme}://{host_fmt}:{p}"),
            None => format!("{scheme}://{host_fmt}"),
        };
        if !self.base_path.is_empty() {
            out.push_str(&self.base_path);
        }
        out
    }

    pub fn to_uri(&self) -> String {
        let mut out = self.base_url();
        if let Some(ref fp) = self.tls_fingerprint {
            out.push_str("?fp=");
            out.push_str(&percent_encode(fp));
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshEndpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_socket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tls: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
}

impl SshEndpoint {
    pub fn target_spec(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn to_uri(&self) -> String {
        let mut out = String::from("ssh://");
        if let Some(ref u) = self.user {
            out.push_str(u);
            out.push('@');
        }
        out.push_str(&format_host_for_url(&self.host));
        if let Some(p) = self.ssh_port {
            out.push_str(&format!(":{p}"));
        }
        let mut params: Vec<String> = Vec::new();
        if let Some(ref s) = self.remote_socket {
            params.push(format!("socket={}", percent_encode(s)));
        }
        if let Some(p) = self.remote_port {
            params.push(format!("port={p}"));
        }
        if let Some(ref id) = self.identity {
            params.push(format!("identity={}", percent_encode(id)));
        }
        if self.tls {
            params.push("tls=1".to_string());
        }
        if let Some(ref fp) = self.tls_fingerprint {
            params.push(format!("fp={}", percent_encode(fp)));
        }
        if !params.is_empty() {
            out.push('?');
            out.push_str(&params.join("&"));
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoshEndpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub udp_port: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
}

impl MoshEndpoint {
    pub fn target_spec(&self) -> String {
        match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        }
    }

    pub fn to_uri(&self) -> String {
        let mut out = String::from("mosh://");
        if let Some(ref u) = self.user {
            out.push_str(u);
            out.push('@');
        }
        out.push_str(&format_host_for_url(&self.host));
        if let Some(p) = self.ssh_port {
            out.push_str(&format!(":{p}"));
        }
        let mut params: Vec<String> = Vec::new();
        if let Some(ref udp) = self.udp_port {
            params.push(format!("udp_port={}", percent_encode(udp)));
        }
        if let Some(ref id) = self.identity {
            params.push(format!("identity={}", percent_encode(id)));
        }
        if let Some(ref blk) = self.block {
            params.push(format!("block={}", percent_encode(blk)));
        }
        if !params.is_empty() {
            out.push('?');
            out.push_str(&params.join("&"));
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayEndpoint {
    pub tls: bool,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub host_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
}

impl RelayEndpoint {
    /// Base HTTP(S) origin of the `kore-relay` edge server (without trailing slash).
    pub fn relay_http_base_url(&self) -> String {
        let scheme = if self.tls { "https" } else { "http" };
        let host_fmt = format_host_for_url(&self.host);
        match self.port {
            Some(p) => format!("{scheme}://{host_fmt}:{p}"),
            None => format!("{scheme}://{host_fmt}"),
        }
    }

    /// Tunneled HTTP RPC base URL (`/api/relay/<host_id>`) so standard `/api/v2/...`
    /// requests route through `kore-relay` to the target daemon.
    pub fn rpc_base_url(&self) -> String {
        format!(
            "{}/api/relay/{}",
            self.relay_http_base_url(),
            percent_encode(&self.host_id)
        )
    }

    /// Tunneled WebSocket client URL (`ws(s)://.../ws/client/<host_id>`).
    pub fn ws_client_url(&self) -> String {
        let scheme = if self.tls { "wss" } else { "ws" };
        let host_fmt = format_host_for_url(&self.host);
        let origin = match self.port {
            Some(p) => format!("{scheme}://{host_fmt}:{p}"),
            None => format!("{scheme}://{host_fmt}"),
        };
        format!("{origin}/ws/client/{}", percent_encode(&self.host_id))
    }

    pub fn to_uri(&self) -> String {
        let scheme = if self.tls { "relay+tls" } else { "relay" };
        let host_fmt = format_host_for_url(&self.host);
        let mut out = match self.port {
            Some(p) => format!("{scheme}://{host_fmt}:{p}/{}", percent_encode(&self.host_id)),
            None => format!("{scheme}://{host_fmt}/{}", percent_encode(&self.host_id)),
        };
        if let Some(ref fp) = self.tls_fingerprint {
            out.push_str("?fp=");
            out.push_str(&percent_encode(fp));
        }
        out
    }
}

/// Unified multi-transport endpoint model shared by Kore daemon, CLI, and Apple clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "lowercase")]
pub enum KoreEndpointSpec {
    Unix { path: String },
    Http(HttpEndpoint),
    Ssh(SshEndpoint),
    Mosh(MoshEndpoint),
    Relay(RelayEndpoint),
}

impl KoreEndpointSpec {
    /// Parse an explicit URI (`unix://`, `http://`, `https://`, `ws://`, `wss://`, `ssh://`, `mosh://`, `relay://`, `relay+tls://`).
    pub fn parse(raw: &str) -> Result<Self, EndpointError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(EndpointError::Empty);
        }
        if trimmed.chars().any(char::is_control) {
            return Err(EndpointError::ControlChars);
        }
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err(EndpointError::UnsupportedScheme(trimmed.to_string()));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        match scheme.as_str() {
            "unix" => parse_unix(rest),
            "http" | "ws" => parse_http(rest, false),
            "https" | "wss" => parse_http(rest, true),
            "ssh" => parse_ssh(rest),
            "mosh" => parse_mosh(rest),
            "relay" => parse_relay(rest, false),
            "relay+tls" | "relays" => parse_relay(rest, true),
            _ => Err(EndpointError::UnsupportedScheme(scheme)),
        }
    }

    /// Parse an explicit URI, an absolute socket path (`/path/to/daemon.sock`),
    /// or a bare `host:port` (normalized to `http://host:port`).
    pub fn parse_or_host_port(raw: &str) -> Result<Self, EndpointError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(EndpointError::Empty);
        }
        if trimmed.contains("://") {
            return Self::parse(trimmed);
        }
        if trimmed.starts_with('/') {
            return Self::parse(&format!("unix://{trimmed}"));
        }
        if let Some((host_part, port_part)) = trimmed.rsplit_once(':') {
            if !host_part.is_empty()
                && !port_part.is_empty()
                && port_part.bytes().all(|b| b.is_ascii_digit())
            {
                return Self::parse(&format!("http://{trimmed}"));
            }
        }
        Err(EndpointError::UnsupportedScheme(trimmed.to_string()))
    }

    pub fn transport_kind(&self) -> TransportKind {
        match self {
            Self::Unix { .. } => TransportKind::Unix,
            Self::Http(h) => {
                if h.tls {
                    TransportKind::Https
                } else {
                    TransportKind::Http
                }
            }
            Self::Ssh(_) => TransportKind::Ssh,
            Self::Mosh(_) => TransportKind::Mosh,
            Self::Relay(_) => TransportKind::Relay,
        }
    }

    pub fn tls_fingerprint(&self) -> Option<&str> {
        match self {
            Self::Http(h) => h.tls_fingerprint.as_deref(),
            Self::Ssh(s) => s.tls_fingerprint.as_deref(),
            Self::Relay(r) => r.tls_fingerprint.as_deref(),
            _ => None,
        }
    }

    pub fn to_uri(&self) -> String {
        match self {
            Self::Unix { path } => format!("unix://{path}"),
            Self::Http(h) => h.to_uri(),
            Self::Ssh(s) => s.to_uri(),
            Self::Mosh(m) => m.to_uri(),
            Self::Relay(r) => r.to_uri(),
        }
    }
}

impl fmt::Display for KoreEndpointSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_uri())
    }
}

fn parse_unix(rest: &str) -> Result<KoreEndpointSpec, EndpointError> {
    let path = rest.split(['?', '#']).next().unwrap_or("");
    if !path.starts_with('/') || path.len() < 2 {
        return Err(EndpointError::InvalidUnixPath(
            "unix:// endpoint requires an absolute socket path".into(),
        ));
    }
    if path.contains('\0') {
        return Err(EndpointError::InvalidUnixPath("NUL byte in socket path".into()));
    }
    Ok(KoreEndpointSpec::Unix {
        path: path.to_string(),
    })
}

fn parse_http(rest: &str, tls: bool) -> Result<KoreEndpointSpec, EndpointError> {
    if rest.contains('#') {
        return Err(EndpointError::InvalidAuthority("fragments are not allowed".into()));
    }
    let (before_query, query_opt) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let (authority, path_part) = match before_query.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (before_query, String::new()),
    };
    if authority.contains('@') {
        return Err(EndpointError::EmbeddedCredentials);
    }
    let (host, port) = parse_host_and_optional_port(authority)?;
    let base_path = path_part.trim_end_matches('/').to_string();

    let mut tls_fingerprint: Option<String> = None;
    if let Some(q) = query_opt {
        for (k, v) in parse_query_pairs(q) {
            match k.as_str() {
                "fp" | "tls_fingerprint" => {
                    tls_fingerprint = Some(normalize_tls_fingerprint(&v)?);
                }
                other => {
                    return Err(EndpointError::InvalidQueryParam(
                        other.to_string(),
                        "unexpected query parameter on HTTP(S) endpoint (only fp/tls_fingerprint allowed)".into(),
                    ));
                }
            }
        }
    }
    if tls_fingerprint.is_some() && !tls {
        return Err(EndpointError::InvalidQueryParam(
            "fp".into(),
            "TLS fingerprint pinning requires https:// or wss://".into(),
        ));
    }
    Ok(KoreEndpointSpec::Http(HttpEndpoint {
        tls,
        host,
        port,
        base_path,
        tls_fingerprint,
    }))
}

fn parse_ssh(rest: &str) -> Result<KoreEndpointSpec, EndpointError> {
    if rest.contains('#') {
        return Err(EndpointError::InvalidAuthority("fragments are not allowed".into()));
    }
    let (before_query, query_opt) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let (authority, path_opt) = match before_query.split_once('/') {
        Some((a, p)) if !p.is_empty() => (a, Some(format!("/{p}"))),
        Some((a, _)) => (a, None),
        None => (before_query, None),
    };
    let (user, host, ssh_port) = parse_user_host_port(authority)?;

    let mut remote_socket = path_opt;
    let mut remote_port: Option<u16> = None;
    let mut identity: Option<String> = None;
    let mut tls = false;
    let mut tls_fingerprint: Option<String> = None;

    if let Some(q) = query_opt {
        for (k, v) in parse_query_pairs(q) {
            match k.as_str() {
                "socket" => {
                    if !v.starts_with('/') || v.len() < 2 {
                        return Err(EndpointError::InvalidQueryParam(
                            "socket".into(),
                            "must be an absolute remote socket path".into(),
                        ));
                    }
                    remote_socket = Some(v);
                }
                "port" => {
                    let p = parse_nonzero_port(&v).map_err(|_| {
                        EndpointError::InvalidQueryParam("port".into(), format!("invalid port '{v}'"))
                    })?;
                    remote_port = Some(p);
                }
                "identity" => {
                    if v.is_empty() || v.starts_with('-') {
                        return Err(EndpointError::InvalidQueryParam(
                            "identity".into(),
                            "invalid identity file path".into(),
                        ));
                    }
                    identity = Some(v);
                }
                "tls" => {
                    match v.trim().to_ascii_lowercase().as_str() {
                        "1" | "true" | "yes" | "on" => tls = true,
                        "0" | "false" | "no" | "off" => tls = false,
                        _ => {
                            return Err(EndpointError::InvalidQueryParam(
                                "tls".into(),
                                format!("invalid boolean '{v}'"),
                            ));
                        }
                    }
                }
                "fp" | "tls_fingerprint" => {
                    tls_fingerprint = Some(normalize_tls_fingerprint(&v)?);
                    tls = true;
                }
                other => {
                    return Err(EndpointError::InvalidQueryParam(
                        other.to_string(),
                        "unknown ssh query parameter".into(),
                    ));
                }
            }
        }
    }

    if remote_socket.is_some() && remote_port.is_some() {
        return Err(EndpointError::InvalidQueryParam(
            "socket/port".into(),
            "specify either socket or port, not both".into(),
        ));
    }

    Ok(KoreEndpointSpec::Ssh(SshEndpoint {
        user,
        host,
        ssh_port,
        remote_socket,
        remote_port,
        identity,
        tls,
        tls_fingerprint,
    }))
}

fn parse_mosh(rest: &str) -> Result<KoreEndpointSpec, EndpointError> {
    if rest.contains('#') {
        return Err(EndpointError::InvalidAuthority("fragments are not allowed".into()));
    }
    let (before_query, query_opt) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let authority = before_query.trim_end_matches('/');
    if authority.contains('/') {
        return Err(EndpointError::InvalidAuthority(
            "mosh:// does not accept a URL path (use ?block=...)".into(),
        ));
    }
    let (user, host, auth_port) = parse_user_host_port(authority)?;

    let mut ssh_port = auth_port;
    let mut udp_port: Option<String> = None;
    let mut identity: Option<String> = None;
    let mut block: Option<String> = None;

    if let Some(q) = query_opt {
        for (k, v) in parse_query_pairs(q) {
            match k.as_str() {
                "ssh_port" => {
                    let p = parse_nonzero_port(&v).map_err(|_| {
                        EndpointError::InvalidQueryParam("ssh_port".into(), format!("invalid port '{v}'"))
                    })?;
                    ssh_port = Some(p);
                }
                "udp_port" => {
                    validate_udp_port_spec(&v)?;
                    udp_port = Some(v);
                }
                "identity" => {
                    if v.is_empty() || v.starts_with('-') {
                        return Err(EndpointError::InvalidQueryParam(
                            "identity".into(),
                            "invalid identity file path".into(),
                        ));
                    }
                    identity = Some(v);
                }
                "block" => {
                    if v.is_empty() || v.chars().any(char::is_control) {
                        return Err(EndpointError::InvalidQueryParam(
                            "block".into(),
                            "invalid block identifier".into(),
                        ));
                    }
                    block = Some(v);
                }
                other => {
                    return Err(EndpointError::InvalidQueryParam(
                        other.to_string(),
                        "unknown mosh query parameter".into(),
                    ));
                }
            }
        }
    }

    Ok(KoreEndpointSpec::Mosh(MoshEndpoint {
        user,
        host,
        ssh_port,
        udp_port,
        identity,
        block,
    }))
}

fn parse_relay(rest: &str, tls: bool) -> Result<KoreEndpointSpec, EndpointError> {
    if rest.contains('#') {
        return Err(EndpointError::InvalidAuthority(
            "fragments are not allowed".into(),
        ));
    }
    let (before_query, query_opt) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let (authority, path_host_opt) = match before_query.split_once('/') {
        Some((a, p)) => {
            let trimmed_p = p.trim_matches('/');
            if trimmed_p.is_empty() {
                (a, None)
            } else if trimmed_p.contains('/') {
                return Err(EndpointError::InvalidAuthority(format!(
                    "relay:// path must be a single host_id segment, got '/{p}'"
                )));
            } else {
                (a, Some(percent_decode(trimmed_p)?))
            }
        }
        None => (before_query, None),
    };
    if authority.contains('@') {
        return Err(EndpointError::EmbeddedCredentials);
    }
    let (host, port) = parse_host_and_optional_port(authority)?;

    let mut host_id = path_host_opt;
    let mut tls_fingerprint: Option<String> = None;
    if let Some(q) = query_opt {
        for (k, v) in parse_query_pairs(q) {
            match k.as_str() {
                "host" | "host_id" => {
                    if v.trim().is_empty() {
                        return Err(EndpointError::InvalidQueryParam(
                            k,
                            "host_id must not be empty".into(),
                        ));
                    }
                    host_id = Some(v.trim().to_string());
                }
                "fp" | "tls_fingerprint" => {
                    tls_fingerprint = Some(normalize_tls_fingerprint(&v)?);
                }
                other => {
                    return Err(EndpointError::InvalidQueryParam(
                        other.to_string(),
                        "unexpected query parameter on relay endpoint (only host/host_id and fp/tls_fingerprint allowed)".into(),
                    ));
                }
            }
        }
    }
    if tls_fingerprint.is_some() && !tls {
        return Err(EndpointError::InvalidQueryParam(
            "fp".into(),
            "TLS fingerprint pinning requires relay+tls://".into(),
        ));
    }
    let Some(hid) = host_id else {
        return Err(EndpointError::InvalidAuthority(
            "relay:// endpoint requires a target host_id (relay://host:port/<host_id> or ?host=<host_id>)".into(),
        ));
    };
    if hid == "." || hid == ".." || hid.contains("..") || !crate::auth::is_valid_id(&hid) {
        return Err(EndpointError::InvalidAuthority(format!(
            "invalid relay host_id '{hid}'"
        )));
    }
    Ok(KoreEndpointSpec::Relay(RelayEndpoint {
        tls,
        host,
        port,
        host_id: hid,
        tls_fingerprint,
    }))
}

fn validate_udp_port_spec(spec: &str) -> Result<(), EndpointError> {
    if let Some((a, b)) = spec.split_once(':') {
        let start = parse_nonzero_port(a).map_err(|_| {
            EndpointError::InvalidQueryParam("udp_port".into(), format!("invalid start port in '{spec}'"))
        })?;
        let end = parse_nonzero_port(b).map_err(|_| {
            EndpointError::InvalidQueryParam("udp_port".into(), format!("invalid end port in '{spec}'"))
        })?;
        if start > end {
            return Err(EndpointError::InvalidQueryParam(
                "udp_port".into(),
                format!("start port {start} > end port {end}"),
            ));
        }
        Ok(())
    } else {
        parse_nonzero_port(spec).map_err(|_| {
            EndpointError::InvalidQueryParam("udp_port".into(), format!("invalid port '{spec}'"))
        })?;
        Ok(())
    }
}

fn parse_user_host_port(authority: &str) -> Result<(Option<String>, String, Option<u16>), EndpointError> {
    if authority.is_empty() {
        return Err(EndpointError::InvalidAuthority("empty authority".into()));
    }
    let (user_opt, hostport) = match authority.rsplit_once('@') {
        Some((u, hp)) => {
            if u.is_empty()
                || u.starts_with('-')
                || u.contains(':')
                || u.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(EndpointError::InvalidAuthority(format!("invalid SSH user '{u}'")));
            }
            (Some(percent_decode(u)?), hp)
        }
        None => (None, authority),
    };
    let (host, port) = parse_host_and_optional_port(hostport)?;
    if host.starts_with('-') {
        return Err(EndpointError::InvalidAuthority(format!(
            "hostname must not start with '-': '{host}'"
        )));
    }
    Ok((user_opt, host, port))
}

fn parse_host_and_optional_port(authority: &str) -> Result<(String, Option<u16>), EndpointError> {
    if authority.is_empty() {
        return Err(EndpointError::InvalidAuthority("missing host".into()));
    }
    if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| EndpointError::InvalidAuthority("unclosed IPv6 bracket".into()))?;
        let host = &authority[1..close];
        if host.is_empty() || host.chars().any(char::is_whitespace) {
            return Err(EndpointError::InvalidAuthority("invalid IPv6 host".into()));
        }
        let rest = &authority[close + 1..];
        let port = if rest.is_empty() {
            None
        } else if let Some(p_str) = rest.strip_prefix(':') {
            Some(parse_nonzero_port(p_str)?)
        } else {
            return Err(EndpointError::InvalidAuthority(format!(
                "unexpected trailing authority characters '{rest}'"
            )));
        };
        return Ok((host.to_string(), port));
    }

    if authority.chars().any(char::is_whitespace) {
        return Err(EndpointError::InvalidAuthority("whitespace in host".into()));
    }
    if let Some((h, p_str)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err(EndpointError::InvalidAuthority(
                "IPv6 address must be enclosed in brackets [...]".into(),
            ));
        }
        if h.is_empty() {
            return Err(EndpointError::InvalidAuthority("missing host before port".into()));
        }
        let port = parse_nonzero_port(p_str)?;
        Ok((h.to_string(), Some(port)))
    } else {
        Ok((authority.to_string(), None))
    }
}

fn parse_nonzero_port(raw: &str) -> Result<u16, EndpointError> {
    let p: u16 = raw
        .parse()
        .map_err(|_| EndpointError::InvalidPort(raw.to_string()))?;
    if p == 0 {
        return Err(EndpointError::InvalidPort("port must be >= 1".into()));
    }
    Ok(p)
}

fn format_host_for_url(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

pub fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|seg| !seg.is_empty())
        .map(|seg| match seg.split_once('=') {
            Some((k, v)) => (
                percent_decode(k).unwrap_or_else(|_| k.to_string()),
                percent_decode(v).unwrap_or_else(|_| v.to_string()),
            ),
            None => (percent_decode(seg).unwrap_or_else(|_| seg.to_string()), String::new()),
        })
        .collect()
}

pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

pub fn percent_decode(input: &str) -> Result<String, EndpointError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(EndpointError::InvalidAuthority(
                        "truncated percent-encoding".into(),
                    ));
                }
                let hi = hex_nibble(bytes[i + 1]).ok_or_else(|| {
                    EndpointError::InvalidAuthority("invalid percent-encoding".into())
                })?;
                let lo = hex_nibble(bytes[i + 2]).ok_or_else(|| {
                    EndpointError::InvalidAuthority("invalid percent-encoding".into())
                })?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out)
        .map_err(|_| EndpointError::InvalidAuthority("invalid UTF-8 in percent-encoded field".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_transport_schemes() {
        let u = KoreEndpointSpec::parse("unix:///tmp/kore-v2-1000/daemon.sock").unwrap();
        assert_eq!(u.transport_kind(), TransportKind::Unix);
        assert_eq!(u.to_uri(), "unix:///tmp/kore-v2-1000/daemon.sock");

        let fp = "a".repeat(64);
        let h = KoreEndpointSpec::parse(&format!(
            "https://studio.example.test:8198/proxy?fp=SHA256:{fp}"
        ))
        .unwrap();
        assert_eq!(h.transport_kind(), TransportKind::Https);
        assert_eq!(h.tls_fingerprint(), Some(format!("sha256:{fp}").as_str()));
        if let KoreEndpointSpec::Http(ref http) = h {
            assert_eq!(http.base_url(), "https://studio.example.test:8198/proxy");
            assert_eq!(http.ws_base_url(), "wss://studio.example.test:8198/proxy");
        } else {
            panic!("expected Http");
        }

        let s = KoreEndpointSpec::parse(
            "ssh://alice@192.0.2.10:2222?socket=%2Ftmp%2Fkore%2Fdaemon.sock&identity=%2Fkeys%2Fid_ed25519",
        )
        .unwrap();
        assert_eq!(s.transport_kind(), TransportKind::Ssh);
        if let KoreEndpointSpec::Ssh(ref ssh) = s {
            assert_eq!(ssh.user.as_deref(), Some("alice"));
            assert_eq!(ssh.host, "192.0.2.10");
            assert_eq!(ssh.ssh_port, Some(2222));
            assert_eq!(ssh.remote_socket.as_deref(), Some("/tmp/kore/daemon.sock"));
            assert_eq!(ssh.identity.as_deref(), Some("/keys/id_ed25519"));
        } else {
            panic!("expected Ssh");
        }

        let m = KoreEndpointSpec::parse(
            "mosh://bob@host.example.test:2200?udp_port=60000:60010&block=work",
        )
        .unwrap();
        assert_eq!(m.transport_kind(), TransportKind::Mosh);
        if let KoreEndpointSpec::Mosh(ref mosh) = m {
            assert_eq!(mosh.user.as_deref(), Some("bob"));
            assert_eq!(mosh.host, "host.example.test");
            assert_eq!(mosh.ssh_port, Some(2200));
            assert_eq!(mosh.udp_port.as_deref(), Some("60000:60010"));
            assert_eq!(mosh.block.as_deref(), Some("work"));
        } else {
            panic!("expected Mosh");
        }

        let r1 = KoreEndpointSpec::parse("relay://edge.example.test:8199/gpu-node-1").unwrap();
        assert_eq!(r1.transport_kind(), TransportKind::Relay);
        assert_eq!(r1.to_uri(), "relay://edge.example.test:8199/gpu-node-1");
        if let KoreEndpointSpec::Relay(ref rel) = r1 {
            assert!(!rel.tls);
            assert_eq!(rel.host, "edge.example.test");
            assert_eq!(rel.port, Some(8199));
            assert_eq!(rel.host_id, "gpu-node-1");
            assert_eq!(rel.rpc_base_url(), "http://edge.example.test:8199/api/relay/gpu-node-1");
            assert_eq!(rel.ws_client_url(), "ws://edge.example.test:8199/ws/client/gpu-node-1");
        } else {
            panic!("expected Relay");
        }

        let r2 = KoreEndpointSpec::parse(&format!(
            "relay+tls://edge.example.test:8443?host=mac-studio&fp=sha256:{fp}"
        ))
        .unwrap();
        assert_eq!(r2.transport_kind(), TransportKind::Relay);
        assert_eq!(r2.tls_fingerprint(), Some(format!("sha256:{fp}").as_str()));
        if let KoreEndpointSpec::Relay(ref rel) = r2 {
            assert!(rel.tls);
            assert_eq!(rel.host_id, "mac-studio");
            assert_eq!(rel.rpc_base_url(), "https://edge.example.test:8443/api/relay/mac-studio");
            assert_eq!(rel.ws_client_url(), "wss://edge.example.test:8443/ws/client/mac-studio");
        } else {
            panic!("expected Relay");
        }
    }

    #[test]
    fn rejects_injection_and_malformed_specs() {
        assert!(KoreEndpointSpec::parse("ssh://-oProxyCommand=evil@host").is_err());
        assert!(KoreEndpointSpec::parse("ssh://-badhost").is_err());
        assert!(KoreEndpointSpec::parse("mosh://-badhost").is_err());
        assert!(KoreEndpointSpec::parse("https://user:pass@example.test").is_err());
        assert!(KoreEndpointSpec::parse("http://example.test?fp=sha256:0000000000000000000000000000000000000000000000000000000000000000").is_err());
        assert!(KoreEndpointSpec::parse("mosh://host?udp_port=60010:60000").is_err());
        assert!(KoreEndpointSpec::parse("ssh://host?socket=/tmp/a.sock&port=8198").is_err());
        assert!(KoreEndpointSpec::parse("relay://edge.example.test:8199").is_err());
        assert!(KoreEndpointSpec::parse("relay://edge.example.test:8199/host-a?fp=sha256:0000000000000000000000000000000000000000000000000000000000000000").is_err());
        assert!(KoreEndpointSpec::parse("relay://edge.example.test:8199/a/b").is_err());
        assert!(KoreEndpointSpec::parse("relay://edge.example.test:8199/..").is_err());
    }

    #[test]
    fn tls_pin_parses_colon_and_spki_forms() {
        let colon = "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99";
        let pin = TlsPin::parse(&format!("sha256:{colon}")).unwrap();
        assert_eq!(
            pin.canonical(),
            "sha256:aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899"
        );
        let spki_pin = TlsPin::parse(&format!("spki-sha256:{colon}")).unwrap();
        assert_eq!(
            spki_pin.canonical(),
            "spki-sha256:aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899"
        );
        assert!(TlsPin::parse("md5:aabb").is_err());
        assert!(TlsPin::parse("sha256:deadbeef").is_err());
    }

    #[test]
    fn extracts_spki_from_minimal_x509_der() {
        // Construct minimal valid DER structure:
        // Certificate = SEQ { TBS = SEQ { [0] v3, serial, sigAlg, issuer, validity, subject, SPKI }, sigAlg, sigVal }
        fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
            let mut out = vec![tag];
            if body.len() < 128 {
                out.push(body.len() as u8);
            } else {
                out.push(0x82);
                out.push((body.len() >> 8) as u8);
                out.push((body.len() & 0xff) as u8);
            }
            out.extend_from_slice(body);
            out
        }
        let spki = der_tlv(0x30, &[0x03, 0x04, 0x00, 0x04, 0x11, 0x22]);
        let mut tbs_body = Vec::new();
        tbs_body.extend(der_tlv(0xA0, &[0x02, 0x01, 0x02])); // v3
        tbs_body.extend(der_tlv(0x02, &[0x01])); // serial
        tbs_body.extend(der_tlv(0x30, &[])); // sig alg
        tbs_body.extend(der_tlv(0x30, &[])); // issuer
        tbs_body.extend(der_tlv(0x30, &[])); // validity
        tbs_body.extend(der_tlv(0x30, &[])); // subject
        tbs_body.extend(&spki); // SPKI
        let tbs = der_tlv(0x30, &tbs_body);
        let mut cert_body = Vec::new();
        cert_body.extend(&tbs);
        cert_body.extend(der_tlv(0x30, &[]));
        cert_body.extend(der_tlv(0x03, &[0x00]));
        let cert = der_tlv(0x30, &cert_body);

        let extracted = extract_x509_spki_der(&cert).expect("extract SPKI");
        assert_eq!(extracted, spki.as_slice());

        let cert_fp = cert_sha256_fingerprint(&cert);
        let spki_fp = spki_sha256_fingerprint(&cert).unwrap();
        assert!(TlsPin::parse(&cert_fp).unwrap().matches_cert_der(&cert));
        assert!(TlsPin::parse(&spki_fp).unwrap().matches_cert_der(&cert));
    }
}
