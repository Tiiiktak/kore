//! Rex-aligned single-use device pairing sessions and persisted scoped client tokens.
//!
//! Security properties:
//! - Pairing codes are short-lived (default 5 min, max 30 min), single-use, and compared
//!   in constant time (`kore_proto::auth::ct_eq`) across all active sessions.
//! - `POST /api/v2/pair/claim` is rate-limited (sliding 60s window per client & global).
//! - Issued client bearer tokens are persisted ONLY as SHA-256 hashes in
//!   `<runtime_dir>/state/paired_clients.json` (`0600` atomic write).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kore_proto::auth::{ct_eq, generate_token};
use kore_proto::endpoint::TransportKind;
use kore_proto::pairing::{
    KorePairingUri, PairClaimRequest, PairClaimResponse, PairSessionCreateResponse,
    PairedDeviceInfo,
};
use kore_proto::qr::render_qr_utf8;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::share_store::{read_json, sha256_hex, unix_now, write_json_atomic};

const MAX_ACTIVE_SESSIONS: usize = 32;
const MAX_PAIRED_CLIENTS: usize = 256;
const RATE_WINDOW_SECS: u64 = 60;
const MAX_FAILED_PER_KEY_PER_MIN: usize = 8;
const MAX_FAILED_GLOBAL_PER_MIN: usize = 30;

#[derive(Debug, Clone)]
struct PendingPairSession {
    code: String,
    addrs: Vec<String>,
    scope: Vec<String>,
    expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PairedClientRecord {
    token_id: String,
    device_name: String,
    client_kind: String,
    scope: Vec<String>,
    created_at: u64,
    #[serde(default)]
    last_used_at: u64,
    token_hash: String,
}

impl PairedClientRecord {
    fn to_public(&self) -> PairedDeviceInfo {
        PairedDeviceInfo {
            token_id: self.token_id.clone(),
            device_name: self.device_name.clone(),
            client_kind: self.client_kind.clone(),
            scope: self.scope.clone(),
            created_at: self.created_at,
            last_used_at: self.last_used_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimError {
    RateLimited { retry_after_secs: u64 },
    InvalidCode,
}

struct PairingInner {
    sessions: Vec<PendingPairSession>,
    clients: Vec<PairedClientRecord>,
    failed_by_key: HashMap<String, VecDeque<u64>>,
    failed_global: VecDeque<u64>,
}

#[derive(Clone)]
pub struct PairingManager {
    store_path: PathBuf,
    inner: Arc<Mutex<PairingInner>>,
}

impl PairingManager {
    pub fn open(state_dir: &Path) -> Self {
        let store_path = state_dir.join("paired_clients.json");
        let clients: Vec<PairedClientRecord> = read_json(&store_path).unwrap_or_default();
        Self {
            store_path,
            inner: Arc::new(Mutex::new(PairingInner {
                sessions: Vec::new(),
                clients,
                failed_by_key: HashMap::new(),
                failed_global: VecDeque::new(),
            })),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_session(
        &self,
        host_id: &str,
        label: &str,
        addrs: Vec<String>,
        tls_fingerprint: Option<String>,
        transport: Option<TransportKind>,
        ttl_s: u64,
        scope: Vec<String>,
    ) -> PairSessionCreateResponse {
        let now = unix_now();
        let clamped_ttl = ttl_s.clamp(60, 1800);
        let expires_at = now + clamped_ttl;
        let session_id = format!("pair_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let code: String = generate_token().chars().take(24).collect();
        let verify_code = random_six_digits();
        let effective_scope = if scope.is_empty() {
            vec!["terminal".into(), "layout".into(), "fs".into()]
        } else {
            scope
        };

        let uri_model = KorePairingUri {
            host: Some(host_id.to_string()),
            addrs: addrs.clone(),
            code: code.clone(),
            fp: tls_fingerprint.clone(),
            name: Some(label.chars().take(64).collect()),
            transport,
            exp: Some(expires_at),
        };
        let uri = uri_model.to_uri();
        let qr_text = render_qr_utf8(&uri).unwrap_or_default();

        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.sessions.retain(|s| s.expires_at > now);
            if g.sessions.len() >= MAX_ACTIVE_SESSIONS {
                g.sessions.remove(0);
            }
            g.sessions.push(PendingPairSession {
                code: code.clone(),
                addrs: addrs.clone(),
                scope: effective_scope,
                expires_at,
            });
        }

        PairSessionCreateResponse {
            ok: true,
            session_id,
            code,
            verify_code,
            uri,
            qr_text,
            expires_at,
            ttl_s: clamped_ttl,
            addrs,
            tls_fingerprint,
        }
    }

    /// Claim a single-use pairing code, enforcing rate limiting and constant-time comparison.
    pub fn claim(
        &self,
        client_key: &str,
        req: &PairClaimRequest,
        host_id: &str,
        label: &str,
        fallback_endpoints: Vec<String>,
        tls_fingerprint: Option<String>,
    ) -> Result<PairClaimResponse, ClaimError> {
        let now = unix_now();
        let candidate = req.code.trim();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        // 1. Prune expired rate-limit windows
        let cutoff = now.saturating_sub(RATE_WINDOW_SECS);
        while g.failed_global.front().is_some_and(|&ts| ts <= cutoff) {
            g.failed_global.pop_front();
        }
        if g.failed_global.len() >= MAX_FAILED_GLOBAL_PER_MIN {
            let retry_after = g
                .failed_global
                .front()
                .map(|&oldest| (oldest + RATE_WINDOW_SECS).saturating_sub(now).max(1))
                .unwrap_or(5);
            return Err(ClaimError::RateLimited {
                retry_after_secs: retry_after,
            });
        }
        g.failed_by_key.retain(|_, q| {
            while q.front().is_some_and(|&ts| ts <= cutoff) {
                q.pop_front();
            }
            !q.is_empty()
        });
        if let Some(q) = g.failed_by_key.get(client_key) {
            if q.len() >= MAX_FAILED_PER_KEY_PER_MIN {
                let retry_after = q
                    .front()
                    .map(|&oldest| (oldest + RATE_WINDOW_SECS).saturating_sub(now).max(1))
                    .unwrap_or(5);
                return Err(ClaimError::RateLimited {
                    retry_after_secs: retry_after,
                });
            }
        }

        // 2. Prune expired sessions and scan ALL remaining sessions in constant time
        g.sessions.retain(|s| s.expires_at > now);
        let mut matched_idx: Option<usize> = None;
        for (idx, sess) in g.sessions.iter().enumerate() {
            if !candidate.is_empty() && ct_eq(&sess.code, candidate) {
                matched_idx = Some(idx);
            }
        }

        let Some(idx) = matched_idx else {
            g.failed_global.push_back(now);
            g.failed_by_key
                .entry(client_key.to_string())
                .or_default()
                .push_back(now);
            return Err(ClaimError::InvalidCode);
        };

        // 3. Single-use removal + mint scoped client bearer token
        let session = g.sessions.remove(idx);
        let raw_token = format!("kore_c_{}", generate_token());
        let token_id = format!("dev_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let device_name = req
            .device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(64).collect())
            .unwrap_or_else(|| "Kore Client".to_string());
        let client_kind = req
            .client_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| matches!(*s, "macos" | "ios" | "cli" | "web"))
            .unwrap_or("cli")
            .to_string();

        let rec = PairedClientRecord {
            token_id: token_id.clone(),
            device_name,
            client_kind,
            scope: session.scope.clone(),
            created_at: now,
            last_used_at: now,
            token_hash: sha256_hex(&raw_token),
        };

        if g.clients.len() >= MAX_PAIRED_CLIENTS {
            g.clients.remove(0);
        }
        g.clients.push(rec);
        let _ = write_json_atomic(&self.store_path, &g.clients);

        let endpoints = if session.addrs.is_empty() {
            fallback_endpoints
        } else {
            session.addrs
        };

        Ok(PairClaimResponse {
            ok: true,
            token: raw_token,
            token_id,
            scope: session.scope,
            host_id: host_id.to_string(),
            label: label.to_string(),
            endpoints,
            tls_fingerprint,
        })
    }

    /// Constant-time verification of a scoped client bearer token.
    pub fn verify_client_token(&self, raw_token: &str) -> bool {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return false;
        }
        let digest = sha256_hex(trimmed);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut matched_idx: Option<usize> = None;
        for (idx, rec) in g.clients.iter().enumerate() {
            if !rec.token_hash.is_empty() && ct_eq(&rec.token_hash, &digest) {
                matched_idx = Some(idx);
            }
        }
        if let Some(idx) = matched_idx {
            g.clients[idx].last_used_at = unix_now();
            true
        } else {
            false
        }
    }

    pub fn list_devices(&self) -> Vec<PairedDeviceInfo> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clients
            .iter()
            .map(PairedClientRecord::to_public)
            .collect()
    }

    pub fn revoke_device(&self, token_id: &str) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = g.clients.len();
        g.clients.retain(|c| c.token_id != token_id);
        let removed = g.clients.len() < before;
        if removed {
            let _ = write_json_atomic(&self.store_path, &g.clients);
        }
        removed
    }
}

fn random_six_digits() -> String {
    let rng = SystemRandom::new();
    let mut buf = [0u8; 4];
    let _ = rng.fill(&mut buf);
    let n = u32::from_be_bytes(buf) % 1_000_000;
    format!("{n:06}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_session_is_single_use_rate_limited_and_persists_hashed_token() {
        let dir = std::env::temp_dir().join(format!(
            "kore-pair-test-{}-{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mgr = PairingManager::open(&dir);

        let created = mgr.create_session(
            "studio-1",
            "Studio",
            vec!["https://192.0.2.10:8198".into()],
            Some(format!("sha256:{}", "11".repeat(32))),
            Some(TransportKind::Https),
            300,
            vec![],
        );
        assert!(created.ok);
        assert_eq!(created.verify_code.len(), 6);
        assert!(created.uri.starts_with("kore://pair?"));
        assert!(!created.qr_text.is_empty());

        // Claim succeeds once and returns a scoped client token.
        let claimed = mgr
            .claim(
                "client-a",
                &PairClaimRequest {
                    code: created.code.clone(),
                    device_name: Some("My MacBook".into()),
                    client_kind: Some("macos".into()),
                },
                "studio-1",
                "Studio",
                vec![],
                created.tls_fingerprint.clone(),
            )
            .expect("first claim succeeds");
        assert!(claimed.token.starts_with("kore_c_"));
        assert!(mgr.verify_client_token(&claimed.token));
        assert!(!mgr.verify_client_token("wrong-token"));

        // Second claim of the same code MUST fail (single-use).
        let replay = mgr.claim(
            "client-a",
            &PairClaimRequest {
                code: created.code.clone(),
                device_name: None,
                client_kind: None,
            },
            "studio-1",
            "Studio",
            vec![],
            None,
        );
        assert_eq!(replay, Err(ClaimError::InvalidCode));

        // Persisted file must NOT contain the raw token.
        let disk = std::fs::read_to_string(dir.join("paired_clients.json")).unwrap();
        assert!(!disk.contains(&claimed.token));

        // Reopening from disk preserves valid token verification.
        let reloaded = PairingManager::open(&dir);
        assert!(reloaded.verify_client_token(&claimed.token));
        assert_eq!(reloaded.list_devices().len(), 1);
        assert!(reloaded.revoke_device(&claimed.token_id));
        assert!(!reloaded.verify_client_token(&claimed.token));

        // Rate limit triggers after MAX_FAILED_PER_KEY_PER_MIN failed attempts.
        for _ in 0..MAX_FAILED_PER_KEY_PER_MIN {
            assert_eq!(
                reloaded.claim(
                    "attacker",
                    &PairClaimRequest {
                        code: "wrong-code".into(),
                        device_name: None,
                        client_kind: None,
                    },
                    "studio-1",
                    "Studio",
                    vec![],
                    None,
                ),
                Err(ClaimError::InvalidCode)
            );
        }
        let limited = reloaded.claim(
            "attacker",
            &PairClaimRequest {
                code: "wrong-code".into(),
                device_name: None,
                client_kind: None,
            },
            "studio-1",
            "Studio",
            vec![],
            None,
        );
        assert!(matches!(limited, Err(ClaimError::RateLimited { .. })));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
