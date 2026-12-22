//! Persistent share links (SHA-256 hashed tokens), single-use QR pairing codes,
//! short-lived BrowserView proxy tickets, and atomic `0600` JSON file helpers.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use kore_proto::auth::{ct_eq, generate_token};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
const MAX_SHARES: usize = 256;

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_json_atomic<T: Serialize>(path: &Path, val: &T) -> std::io::Result<()> {
    let data = serde_json::to_vec_pretty(val).map_err(std::io::Error::other)?;
    let do_write = || -> std::io::Result<()> {
        let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
        let res = (|| -> std::io::Result<()> {
            let mut f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(&data)?;
            f.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    };
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(do_write)
        }
        _ => do_write(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareRecord {
    pub id: String,
    pub node_ip: String,
    pub name: String,
    pub scope: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub default_view: String,
    #[serde(default)]
    pub label: String,
    pub created_at: u64,
    pub expires_at: u64,
    #[serde(default)]
    pub token_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
}

impl ShareRecord {
    pub fn to_public_json(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(self.id));
        obj.insert("node_ip".into(), json!(self.node_ip));
        obj.insert("name".into(), json!(self.name));
        obj.insert("scope".into(), json!(self.scope));
        obj.insert("mode".into(), json!(self.mode));
        obj.insert("default_view".into(), json!(self.default_view));
        obj.insert("label".into(), json!(self.label));
        obj.insert("created_at".into(), json!(self.created_at));
        obj.insert("expires_at".into(), json!(self.expires_at));
        if let Some(ref sid) = self.session_id {
            obj.insert("session_id".into(), json!(sid));
        }
        if let Some(ref bid) = self.block_id {
            obj.insert("block_id".into(), json!(bid));
        }
        Value::Object(obj)
    }

    pub fn target_block_ref(&self) -> &str {
        self.block_id.as_deref().unwrap_or(&self.name)
    }
}

struct ShareInner {
    shares: Vec<ShareRecord>,
    pair_codes: HashMap<String, u64>,    // code -> expires_at
    wview_tickets: HashMap<String, u64>, // ticket -> expires_at
}

#[derive(Clone)]
pub struct ShareStore {
    shares_path: PathBuf,
    inner: Arc<Mutex<ShareInner>>,
    io_lock: Arc<Mutex<()>>,
}

impl ShareStore {
    pub fn open(state_dir: &Path) -> Self {
        let shares_path = state_dir.join("shares.json");
        let shares: Vec<ShareRecord> = read_json(&shares_path).unwrap_or_default();
        Self {
            shares_path,
            inner: Arc::new(Mutex::new(ShareInner {
                shares,
                pair_codes: HashMap::new(),
                wview_tickets: HashMap::new(),
            })),
            io_lock: Arc::new(Mutex::new(())),
        }
    }

    fn persist_shares_snapshot(&self, snapshot: &[ShareRecord]) {
        let _io = self.io_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = write_json_atomic(&self.shares_path, &snapshot);
    }

    pub fn list_shares(&self, node_ip: &str, name: &str) -> Vec<Value> {
        let now = unix_now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.shares.retain(|s| s.expires_at > now);
        g.shares
            .iter()
            .filter(|s| {
                let node_match = node_ip.is_empty() || s.node_ip.is_empty() || s.node_ip == node_ip;
                let name_match = name.is_empty()
                    || s.name == name
                    || s.block_id.as_deref() == Some(name);
                node_match && name_match
            })
            .map(ShareRecord::to_public_json)
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_share(
        &self,
        node_ip: String,
        name: String,
        scope: String,
        ttl_s: u64,
        label: String,
        mode: String,
        default_view: String,
    ) -> (ShareRecord, String) {
        let now = unix_now();
        let raw_token = generate_token();
        let rec = ShareRecord {
            id: format!("sh_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
            node_ip,
            name,
            scope,
            mode,
            default_view,
            label,
            created_at: now,
            expires_at: now + ttl_s.clamp(60, 30 * 86400),
            token_hash: sha256_hex(&raw_token),
            session_id: None,
            block_id: None,
        };
        let snapshot = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.shares.retain(|s| s.expires_at > now);
            if g.shares.len() >= MAX_SHARES {
                g.shares.remove(0);
            }
            g.shares.push(rec.clone());
            g.shares.clone()
        };
        self.persist_shares_snapshot(&snapshot);
        (rec, raw_token)
    }

    /// Create a share link explicitly bound to `(session_id, block_id)` for v2.1
    /// read-only share principals (`PROTOCOL_V2.md` §Web client).
    pub fn create_scoped_share(
        &self,
        session_id: String,
        block_id: String,
        ttl_s: u64,
        label: String,
    ) -> (ShareRecord, String) {
        self.create_scoped_share_with_meta(
            String::new(),
            block_id.clone(),
            session_id,
            block_id,
            ttl_s,
            label,
        )
    }

    /// Create a scoped share preserving `node_ip` and display `name` so Web/Apple
    /// share modals filtering by `(node_ip, name)` match newly created shares.
    pub fn create_scoped_share_with_meta(
        &self,
        node_ip: String,
        name: String,
        session_id: String,
        block_id: String,
        ttl_s: u64,
        label: String,
    ) -> (ShareRecord, String) {
        let now = unix_now();
        let raw_token = generate_token();
        let display_name = if name.trim().is_empty() {
            block_id.clone()
        } else {
            name
        };
        let rec = ShareRecord {
            id: format!("sh_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
            node_ip,
            name: display_name,
            scope: "read".into(),
            mode: "terminal".into(),
            default_view: "terminal".into(),
            label,
            created_at: now,
            expires_at: now + ttl_s.clamp(60, 30 * 86400),
            token_hash: sha256_hex(&raw_token),
            session_id: Some(session_id),
            block_id: Some(block_id),
        };
        let snapshot = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.shares.retain(|s| s.expires_at > now);
            if g.shares.len() >= MAX_SHARES {
                g.shares.remove(0);
            }
            g.shares.push(rec.clone());
            g.shares.clone()
        };
        self.persist_shares_snapshot(&snapshot);
        (rec, raw_token)
    }

    pub fn verify_share_token(&self, raw_token: &str) -> Option<ShareRecord> {
        if raw_token.trim().is_empty() {
            return None;
        }
        let now = unix_now();
        let digest = sha256_hex(raw_token.trim());
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.shares
            .iter()
            .find(|s| s.expires_at > now && !s.token_hash.is_empty() && ct_eq(&s.token_hash, &digest))
            .cloned()
    }

    pub fn revoke_share(&self, id: &str) -> bool {
        let (changed, snapshot) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let before = g.shares.len();
            g.shares.retain(|s| s.id != id);
            let changed = g.shares.len() != before;
            let snap = if changed { Some(g.shares.clone()) } else { None };
            (changed, snap)
        };
        if let Some(snap) = snapshot {
            self.persist_shares_snapshot(&snap);
        }
        changed
    }

    pub fn create_pair_code(&self, ttl_s: u64) -> (String, u64) {
        let now = unix_now();
        let exp = now + ttl_s.clamp(60, 3600);
        let code: String = generate_token().chars().take(16).collect();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pair_codes.retain(|_, &mut e| e > now);
        if g.pair_codes.len() >= 64 {
            g.pair_codes.clear();
        }
        g.pair_codes.insert(code.clone(), exp);
        (code, exp)
    }

    pub fn redeem_pair_code(&self, code: &str) -> bool {
        let now = unix_now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pair_codes.retain(|_, &mut e| e > now);
        g.pair_codes.remove(code.trim()).is_some()
    }

    pub fn mint_wview_ticket(&self) -> (String, u64) {
        let now = unix_now();
        let exp = now + 900;
        let ticket: String = generate_token().chars().take(24).collect();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.wview_tickets.retain(|_, &mut e| e > now);
        if g.wview_tickets.len() >= 128 {
            g.wview_tickets.clear();
        }
        g.wview_tickets.insert(ticket.clone(), exp);
        (ticket, exp)
    }

    pub fn verify_wview_ticket(&self, ticket: &str) -> bool {
        let now = unix_now();
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.wview_tickets.get(ticket).is_some_and(|&exp| exp > now)
    }
}
