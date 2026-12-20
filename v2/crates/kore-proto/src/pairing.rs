//! Rex-aligned `kore://pair` pairing URI format and REST claim/session contracts.
//!
//! URI grammar:
//! `kore://pair?addrs=<ep1,ep2>&code=<one-time-code>[&host=<host_id>][&fp=<tls_pin>][&name=<label>][&transport=<kind>][&exp=<epoch>]`

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::endpoint::{
    normalize_tls_fingerprint, parse_query_pairs, percent_encode, KoreEndpointSpec, TlsPin,
    TransportKind,
};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PairingError {
    #[error("pairing URI must start with kore://pair?")]
    InvalidScheme,
    #[error("pairing URI contains control characters")]
    ControlChars,
    #[error("missing required pairing parameter: {0}")]
    MissingParam(&'static str),
    #[error("invalid pairing parameter '{0}': {1}")]
    InvalidParam(&'static str, String),
}

/// Parsed `kore://pair?...` pairing payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KorePairingUri {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub addrs: Vec<String>,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<TransportKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exp: Option<u64>,
}

impl KorePairingUri {
    pub fn parse(raw: &str) -> Result<Self, PairingError> {
        let trimmed = raw.trim();
        if trimmed.chars().any(char::is_control) {
            return Err(PairingError::ControlChars);
        }
        let rest = trimmed
            .strip_prefix("kore://pair?")
            .or_else(|| trimmed.strip_prefix("KORE://pair?"))
            .ok_or(PairingError::InvalidScheme)?;

        let mut host: Option<String> = None;
        let mut addrs: Vec<String> = Vec::new();
        let mut code: Option<String> = None;
        let mut fp: Option<String> = None;
        let mut name: Option<String> = None;
        let mut transport: Option<TransportKind> = None;
        let mut exp: Option<u64> = None;

        for (k, v) in parse_query_pairs(rest) {
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match k.as_str() {
                "host" => {
                    if val.len() > 96 {
                        return Err(PairingError::InvalidParam("host", "exceeds 96 chars".into()));
                    }
                    host = Some(val.to_string());
                }
                "addrs" | "addr" | "a" => {
                    for part in val.split(',') {
                        let ep = part.trim();
                        if ep.is_empty() {
                            continue;
                        }
                        let parsed = KoreEndpointSpec::parse_or_host_port(ep).map_err(|e| {
                            PairingError::InvalidParam("addrs", format!("invalid address '{ep}': {e}"))
                        })?;
                        addrs.push(parsed.to_uri());
                    }
                }
                "code" | "t" => {
                    if val.len() < 6 || val.len() > 128 || val.chars().any(char::is_whitespace) {
                        return Err(PairingError::InvalidParam(
                            "code",
                            "must be 6..=128 non-whitespace chars".into(),
                        ));
                    }
                    code = Some(val.to_string());
                }
                "fp" | "tls_fingerprint" => {
                    let norm = normalize_tls_fingerprint(val)
                        .map_err(|e| PairingError::InvalidParam("fp", e.to_string()))?;
                    fp = Some(norm);
                }
                "name" | "n" => {
                    let truncated: String = val.chars().take(64).collect();
                    name = Some(truncated);
                }
                "transport" => {
                    let kind = TransportKind::parse(val).ok_or_else(|| {
                        PairingError::InvalidParam("transport", format!("unknown transport '{val}'"))
                    })?;
                    transport = Some(kind);
                }
                "exp" => {
                    let ts = val.parse::<u64>().map_err(|_| {
                        PairingError::InvalidParam("exp", format!("invalid epoch '{val}'"))
                    })?;
                    exp = Some(ts);
                }
                _ => {
                    // Forward-compatible: ignore unknown optional query params.
                }
            }
        }

        if addrs.is_empty() {
            return Err(PairingError::MissingParam("addrs"));
        }
        let code = code.ok_or(PairingError::MissingParam("code"))?;

        Ok(Self {
            host,
            addrs,
            code,
            fp,
            name,
            transport,
            exp,
        })
    }

    pub fn tls_pin(&self) -> Option<TlsPin> {
        self.fp.as_deref().and_then(|s| TlsPin::parse(s).ok())
    }

    pub fn to_uri(&self) -> String {
        let mut params: Vec<String> = Vec::new();
        if let Some(ref h) = self.host {
            params.push(format!("host={}", percent_encode(h)));
        }
        params.push(format!("addrs={}", percent_encode(&self.addrs.join(","))));
        params.push(format!("code={}", percent_encode(&self.code)));
        if let Some(ref fp) = self.fp {
            params.push(format!("fp={}", percent_encode(fp)));
        }
        if let Some(ref n) = self.name {
            params.push(format!("name={}", percent_encode(n)));
        }
        if let Some(tr) = self.transport {
            params.push(format!("transport={}", tr.as_str()));
        }
        if let Some(exp) = self.exp {
            params.push(format!("exp={exp}"));
        }
        format!("kore://pair?{}", params.join("&"))
    }
}

impl fmt::Display for KorePairingUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_uri())
    }
}

/// Request body for `POST /api/v2/pair` (authenticated daemon endpoint).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PairSessionCreateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope: Vec<String>,
}

/// Response body for `POST /api/v2/pair`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairSessionCreateResponse {
    pub ok: bool,
    pub session_id: String,
    pub code: String,
    pub verify_code: String,
    pub uri: String,
    pub qr_text: String,
    pub expires_at: u64,
    pub ttl_s: u64,
    pub addrs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
}

/// Request body for `POST /api/v2/pair/claim` (unauthenticated, rate-limited, single-use).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairClaimRequest {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_kind: Option<String>,
}

/// Response body for `POST /api/v2/pair/claim`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairClaimResponse {
    pub ok: bool,
    pub token: String,
    pub token_id: String,
    pub scope: Vec<String>,
    pub host_id: String,
    pub label: String,
    pub endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
}

/// Public view of a paired client device (never exposes raw token or hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedDeviceInfo {
    pub token_id: String,
    pub device_name: String,
    pub client_kind: String,
    pub scope: Vec<String>,
    pub created_at: u64,
    pub last_used_at: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_uri_roundtrip_and_validation() {
        let fp = format!("sha256:{}", "ab".repeat(32));
        let uri = KorePairingUri {
            host: Some("studio-1".into()),
            addrs: vec![
                "https://192.0.2.10:8198".into(),
                "ssh://alice@192.0.2.10".into(),
            ],
            code: "Xq3vR8pL2mN0aB7cD4eF99".into(),
            fp: Some(fp.clone()),
            name: Some("Studio".into()),
            transport: Some(TransportKind::Https),
            exp: Some(1800000000),
        };
        let encoded = uri.to_uri();
        assert!(encoded.starts_with("kore://pair?"));
        let decoded = KorePairingUri::parse(&encoded).unwrap();
        assert_eq!(decoded, uri);
        assert_eq!(decoded.tls_pin().unwrap().canonical(), fp);
    }

    #[test]
    fn pairing_uri_rejects_missing_required_and_bad_fp() {
        assert!(KorePairingUri::parse("https://example.test").is_err());
        assert!(KorePairingUri::parse("kore://pair?code=abcdef123456").is_err());
        assert!(KorePairingUri::parse("kore://pair?addrs=https://192.0.2.10:8198").is_err());
        assert!(KorePairingUri::parse("kore://pair?addrs=https://192.0.2.10:8198&code=abcdef123456&fp=bad").is_err());
    }
}
