//! Unified persisted idempotency store for `kore-daemon`.
//!
//! One host-local JSON file (`<runtime_dir>/idempotency.json`, mode `0600`,
//! atomic temp-file + `fsync` + rename writes) backs both:
//! - the v2.1 RPC idempotency cache (`session.create`, `session.new_window`,
//!   `session.new_split`, `session.new_block`, `session.new_layer`,
//!   `batch.apply`), keyed by principal + method + `idempotency_key`; and
//! - the legacy REST `client_request_id` replay cache (`POST /api/v2/blocks`),
//!   under the [`CLIENT_REQUEST_ID_NAMESPACE`] namespace.
//!
//! Entries expire by wall clock after [`IDEMPOTENCY_TTL_SECS`] (overridable via
//! `KORE_IDEMPOTENCY_TTL_SECS`, clamped to `1..=3600`), so a daemon restart
//! within the TTL still replays previously acknowledged calls. The store is
//! bounded to [`MAX_ENTRIES`], evicting the oldest entry first. A corrupt or
//! unreadable file warns and starts empty; write failures warn and never fail
//! the RPC.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kore_proto::object_model::{
    ErrorCode, PrincipalIdentity, RpcError, IDEMPOTENCY_KEY_MAX_BYTES, IDEMPOTENCY_TTL_SECS,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

/// File name inside the daemon runtime directory.
pub const IDEMPOTENCY_FILENAME: &str = "idempotency.json";
/// Environment override for the TTL in seconds (clamped to `1..=3600`).
pub const IDEMPOTENCY_TTL_ENV: &str = "KORE_IDEMPOTENCY_TTL_SECS";
/// Maximum number of persisted entries; the oldest entry is evicted first.
pub const MAX_ENTRIES: usize = 1024;
/// Namespace used by the legacy REST `client_request_id` replay cache.
pub const CLIENT_REQUEST_ID_NAMESPACE: &str = "client_request_id";
/// Current on-disk schema version.
const FILE_VERSION: u32 = 1;
const MIN_TTL_SECS: u64 = 1;
const MAX_TTL_SECS: u64 = 3600;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
struct Entry {
    created_at_unix_ms: u64,
    value: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredEntry {
    namespace: String,
    key: String,
    created_at_unix_ms: u64,
    value: Value,
}

#[derive(Debug, Serialize, Deserialize)]
struct StoredFile {
    version: u32,
    #[serde(default)]
    entries: Vec<StoredEntry>,
}

/// Bounded, persisted, wall-clock-TTL idempotency cache keyed by
/// `(namespace, key)`.
pub struct IdempotencyStore {
    /// `None` selects an in-memory-only store (unit tests); daemon instances
    /// always persist to `<runtime_dir>/idempotency.json`.
    path: Option<PathBuf>,
    ttl_ms: u64,
    entries: Mutex<HashMap<(String, String), Entry>>,
}

impl IdempotencyStore {
    /// Open (or start empty) the persisted store at `path`, using the default
    /// TTL or `KORE_IDEMPOTENCY_TTL_SECS` when set.
    pub fn new(path: PathBuf) -> Self {
        let ttl = parse_ttl_env(std::env::var(IDEMPOTENCY_TTL_ENV).ok().as_deref());
        Self::with_ttl_ms(Some(path), ttl.as_millis() as u64)
    }

    /// Open the persisted store at `path` with an explicit TTL. Used by unit
    /// tests and callers that need a non-default expiry window.
    pub fn with_ttl(path: PathBuf, ttl: Duration) -> Self {
        let ttl_ms = (ttl.as_millis().max(1)).min(u64::MAX as u128) as u64;
        Self::with_ttl_ms(Some(path), ttl_ms)
    }

    /// In-memory-only store (no disk I/O) for unit tests that exercise
    /// eviction/expiry in bulk.
    #[cfg(test)]
    fn in_memory(ttl: Duration) -> Self {
        let ttl_ms = (ttl.as_millis().max(1)).min(u64::MAX as u128) as u64;
        Self::with_ttl_ms(None, ttl_ms)
    }

    fn with_ttl_ms(path: Option<PathBuf>, ttl_ms: u64) -> Self {
        let ttl_ms = ttl_ms.max(1);
        let entries = match path.as_deref() {
            Some(p) => load_entries(p, ttl_ms),
            None => HashMap::new(),
        };
        Self {
            path,
            ttl_ms,
            entries: Mutex::new(entries),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn ttl(&self) -> Duration {
        Duration::from_millis(self.ttl_ms)
    }

    /// Exact key validation preserved from the in-memory `RpcIdempotencyCache`.
    pub fn validate_key(key: &str) -> Result<(), RpcError> {
        if key.is_empty()
            || key.len() > IDEMPOTENCY_KEY_MAX_BYTES
            || key.chars().any(char::is_control)
        {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("idempotency_key must be 1..={IDEMPOTENCY_KEY_MAX_BYTES} bytes with no control characters"),
            ));
        }
        Ok(())
    }

    /// Look up an RPC idempotency entry for `(principal, method, key)`.
    pub fn get(&self, principal: &PrincipalIdentity, method: &str, key: &str) -> Option<Value> {
        self.get_scoped(&principal_method_namespace(principal, method), key)
    }

    /// Insert an RPC idempotency entry for `(principal, method, key)`.
    pub fn insert(&self, principal: &PrincipalIdentity, method: &str, key: &str, value: Value) {
        self.insert_scoped(&principal_method_namespace(principal, method), key, value);
    }

    /// Look up an entry in an explicit namespace (e.g. [`CLIENT_REQUEST_ID_NAMESPACE`]).
    pub fn get_scoped(&self, namespace: &str, key: &str) -> Option<Value> {
        let now = now_unix_ms();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired(&mut g, now, self.ttl_ms);
        g.get(&(namespace.to_string(), key.to_string()))
            .map(|e| e.value.clone())
    }

    /// Insert an entry in an explicit namespace, stamped with the current wall clock.
    pub fn insert_scoped(&self, namespace: &str, key: &str, value: Value) {
        self.insert_entry(namespace, key, now_unix_ms(), value);
    }

    /// Insert an entry with an explicit creation timestamp (used by the
    /// `client_request_id` facade, which tracks `Instant`-based ages).
    pub fn insert_scoped_at(
        &self,
        namespace: &str,
        key: &str,
        created_at_unix_ms: u64,
        value: Value,
    ) {
        self.insert_entry(namespace, key, created_at_unix_ms, value);
    }

    fn insert_entry(
        &self,
        namespace: &str,
        key: &str,
        created_at_unix_ms: u64,
        value: Value,
    ) {
        let now = now_unix_ms();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired(&mut g, now, self.ttl_ms);
        while g.len() >= MAX_ENTRIES {
            let Some(oldest) = oldest_key(&g) else { break };
            g.remove(&oldest);
        }
        g.insert(
            (namespace.to_string(), key.to_string()),
            Entry {
                created_at_unix_ms,
                value,
            },
        );
        self.persist(&g);
    }

    /// Snapshot all unexpired entries in `namespace` as `(key, created_at_unix_ms, value)`.
    pub fn snapshot_scoped(&self, namespace: &str) -> Vec<(String, u64, Value)> {
        let now = now_unix_ms();
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        prune_expired(&mut g, now, self.ttl_ms);
        g.iter()
            .filter(|((ns, _), _)| ns == namespace)
            .map(|((_, key), e)| (key.clone(), e.created_at_unix_ms, e.value.clone()))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn persist(&self, entries: &HashMap<(String, String), Entry>) {
        let Some(path) = self.path.as_ref() else { return };
        let file = StoredFile {
            version: FILE_VERSION,
            entries: entries
                .iter()
                .map(|((namespace, key), e)| StoredEntry {
                    namespace: namespace.clone(),
                    key: key.clone(),
                    created_at_unix_ms: e.created_at_unix_ms,
                    value: e.value.clone(),
                })
                .collect(),
        };
        let bytes = match serde_json::to_vec(&file) {
            Ok(b) => b,
            Err(e) => {
                warn!(error = %e, "serialize idempotency store failed");
                return;
            }
        };
        let path = path.clone();
        let res = run_blocking_io(|| write_atomic(&path, &bytes));
        if let Err(e) = res {
            warn!(path = %path.display(), error = %e, "persist idempotency store failed");
        }
    }
}

/// Stamped that never collides across different principals or methods.
/// Uses a canonical SHA-256 digest of the principal so token/share/peer IDs
/// cannot inject delimiters, followed by the registry method name.
fn principal_method_namespace(principal: &PrincipalIdentity, method: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let mut part = |s: &str| {
        h.update((s.len() as u32).to_be_bytes());
        h.update(s.as_bytes());
    };
    match principal {
        PrincipalIdentity::Peer { uid } => {
            part("peer");
            part(&uid.to_string());
        }
        PrincipalIdentity::Token { token_id } => {
            part("token");
            part(token_id);
        }
        PrincipalIdentity::Share { share_id } => {
            part("share");
            part(share_id);
        }
        PrincipalIdentity::Node { node_id } => {
            part("node");
            part(&node_id.0);
        }
        PrincipalIdentity::Relayed { node_id, uid } => {
            part("relayed");
            part(&node_id.0);
            part(&uid.to_string());
        }
        PrincipalIdentity::Anonymous => part("anonymous"),
    }
    let digest = h.finalize();
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("p:{hex}|{method}")
}

fn parse_ttl_env(raw: Option<&str>) -> Duration {
    let default_secs = IDEMPOTENCY_TTL_SECS.clamp(MIN_TTL_SECS, MAX_TTL_SECS);
    let secs = match raw {
        None => default_secs,
        Some(raw) => match raw.trim().parse::<u64>() {
            Ok(v) => v.clamp(MIN_TTL_SECS, MAX_TTL_SECS),
            Err(_) => {
                warn!(
                    env = IDEMPOTENCY_TTL_ENV,
                    value = %raw,
                    "invalid idempotency TTL override; using default"
                );
                default_secs
            }
        },
    };
    Duration::from_secs(secs)
}

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn prune_expired(entries: &mut HashMap<(String, String), Entry>, now_ms: u64, ttl_ms: u64) {
    entries.retain(|_, e| now_ms.saturating_sub(e.created_at_unix_ms) <= ttl_ms);
}

fn oldest_key(entries: &HashMap<(String, String), Entry>) -> Option<(String, String)> {
    entries
        .iter()
        .min_by(|(ka, ea), (kb, eb)| {
            (ea.created_at_unix_ms, ka)
                .cmp(&(eb.created_at_unix_ms, kb))
        })
        .map(|(k, _)| k.clone())
}

/// Load an existing store file. Any read/parse/security failure warns and
/// falls back to an empty map ("never crash, never fail the RPC").
fn load_entries(path: &Path, ttl_ms: u64) -> HashMap<(String, String), Entry> {
    if !path.exists() {
        return HashMap::new();
    }
    match read_file(path) {
        Ok(file) => {
            let now = now_unix_ms();
            let mut entries: HashMap<(String, String), Entry> = HashMap::new();
            for e in file.entries {
                entries.insert(
                    (e.namespace, e.key),
                    Entry {
                        created_at_unix_ms: e.created_at_unix_ms,
                        value: e.value,
                    },
                );
            }
            prune_expired(&mut entries, now, ttl_ms);
            while entries.len() > MAX_ENTRIES {
                let Some(oldest) = oldest_key(&entries) else { break };
                entries.remove(&oldest);
            }
            entries
        }
        Err(msg) => {
            warn!(path = %path.display(), error = %msg, "idempotency store unreadable or corrupt; starting empty");
            HashMap::new()
        }
    }
}

fn read_file(path: &Path) -> Result<StoredFile, String> {
    // Match model_store/secret hygiene: own regular file, mode 0600.
    kore_proto::fs_sec::verify_private_file(path)
        .map_err(|e| format!("verify private file: {e}"))?;
    let raw = fs::read(path).map_err(|e| format!("read: {e}"))?;
    let file: StoredFile = serde_json::from_slice(&raw).map_err(|e| format!("parse: {e}"))?;
    if file.version != FILE_VERSION {
        return Err(format!(
            "unsupported idempotency store version {} (expected {FILE_VERSION})",
            file.version
        ));
    }
    Ok(file)
}

fn run_blocking_io<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = target
        .parent()
        .ok_or_else(|| format!("idempotency path has no parent: {}", target.display()))?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(IDEMPOTENCY_FILENAME);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!("{file_name}.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        // Defensive: ensure 0600 regardless of umask.
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write {}: {e}", tmp.display()));
    }
    if let Err(e) = fs::rename(&tmp, target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename {} -> {}: {e}", tmp.display(), target.display()));
    }
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

/// Backwards-compatible view of the legacy REST `/api/v2/blocks`
/// `client_request_id` replay cache (`DaemonState::recent_starts`).
///
/// The call site in `api::blocks` treats the value as a map keyed by
/// `client_request_id` with `(Instant, Value)` entries; this type keeps that
/// exact API (`retain` / `get` / `insert`) while backing every insert with the
/// unified [`IdempotencyStore`] under [`CLIENT_REQUEST_ID_NAMESPACE`], so
/// `client_request_id` replays survive a daemon restart within the TTL.
pub struct RecentStartsMap {
    store: Arc<IdempotencyStore>,
    entries: HashMap<String, (Instant, Value)>,
}

impl RecentStartsMap {
    pub fn new(store: Arc<IdempotencyStore>) -> Self {
        let now_ms = now_unix_ms();
        let entries = store
            .snapshot_scoped(CLIENT_REQUEST_ID_NAMESPACE)
            .into_iter()
            .map(|(key, created_at_ms, value)| {
                let age = Duration::from_millis(now_ms.saturating_sub(created_at_ms));
                let ts = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
                (key, (ts, value))
            })
            .collect();
        Self { store, entries }
    }

    pub fn retain<F>(&mut self, f: F)
    where
        F: FnMut(&String, &mut (Instant, Value)) -> bool,
    {
        self.entries.retain(f);
    }

    pub fn get(&self, key: &str) -> Option<&(Instant, Value)> {
        self.entries.get(key)
    }

    pub fn insert(&mut self, key: String, item: (Instant, Value)) {
        let (ts, value) = item;
        let age_ms = ts.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let created_at = now_unix_ms().saturating_sub(age_ms);
        self.store
            .insert_scoped_at(CLIENT_REQUEST_ID_NAMESPACE, &key, created_at, value.clone());
        self.entries.insert(key, (ts, value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::object_model::NodeId;
    use serde_json::json;
    use uuid::Uuid;

    fn tmp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "kore-idem-{tag}-{}-{}",
            std::process::id(),
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        kore_proto::fs_sec::ensure_private_dir(&p).unwrap();
        p
    }

    fn tok(id: &str) -> PrincipalIdentity {
        PrincipalIdentity::Token { token_id: id.into() }
    }

    #[test]
    fn restart_persistence_and_0600_permissions() {
        let dir = tmp_dir("restart");
        let path = dir.join(IDEMPOTENCY_FILENAME);
        let store = IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60));
        store.insert(&tok("t1"), "session.create", "k1", json!({"session_id": "s1"}));
        store.insert_scoped(CLIENT_REQUEST_ID_NAMESPACE, "rid-1", json!({"ok": true}));
        drop(store);

        let meta = fs::metadata(&path).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_eq!(meta.mode() & 0o777, 0o600, "idempotency.json must be 0600");

        // A fresh store on the same path replays entries from disk.
        let reopened = IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60));
        assert_eq!(
            reopened.get(&tok("t1"), "session.create", "k1"),
            Some(json!({"session_id": "s1"}))
        );
        assert_eq!(
            reopened.get_scoped(CLIENT_REQUEST_ID_NAMESPACE, "rid-1"),
            Some(json!({"ok": true}))
        );
        // Different principal/method does not collide.
        assert_eq!(reopened.get(&tok("t2"), "session.create", "k1"), None);
        assert_eq!(reopened.get(&tok("t1"), "session.new_window", "k1"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ttl_expiry_across_get_and_restart() {
        let dir = tmp_dir("ttl");
        let path = dir.join(IDEMPOTENCY_FILENAME);
        let store = IdempotencyStore::with_ttl(path.clone(), Duration::from_millis(40));
        let p = PrincipalIdentity::Peer { uid: 501 };
        store.insert(&p, "session.new_window", "short", json!({"window_id": "w1"}));
        assert_eq!(
            store.get(&p, "session.new_window", "short"),
            Some(json!({"window_id": "w1"}))
        );
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(store.get(&p, "session.new_window", "short"), None);
        let reopened = IdempotencyStore::with_ttl(path.clone(), Duration::from_millis(40));
        assert_eq!(reopened.get(&p, "session.new_window", "short"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cap_evicts_oldest_entry() {
        let store = IdempotencyStore::in_memory(Duration::from_secs(60));
        let base = now_unix_ms().saturating_sub(5_000);
        for i in 0..MAX_ENTRIES {
            store.insert_scoped_at("ns", &format!("k{i:04}"), base + i as u64, json!(i));
        }
        assert_eq!(store.len(), MAX_ENTRIES);
        store.insert_scoped_at("ns", "newest", base + 50_000, json!("last"));
        assert_eq!(store.len(), MAX_ENTRIES);
        assert_eq!(store.get_scoped("ns", "k0000"), None, "oldest must be evicted");
        assert_eq!(store.get_scoped("ns", "k0001"), Some(json!(1)));
        assert_eq!(store.get_scoped("ns", "newest"), Some(json!("last")));
    }

    #[test]
    fn corrupt_or_unreadable_file_is_tolerated() {
        let dir = tmp_dir("corrupt");
        let path = dir.join(IDEMPOTENCY_FILENAME);
        fs::write(&path, b"{ not json").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let store = IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60));
        assert!(store.is_empty());
        // Store remains usable and overwrites the corrupt file atomically.
        store.insert(&tok("t"), "batch.apply", "k", json!({"applied": 1}));
        // Wrong schema version is also tolerated as empty.
        fs::write(&path, br#"{"version":999,"entries":[]}"#).unwrap();
        let reopened = IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60));
        assert!(reopened.is_empty());
        // Unsafe permissions are refused and warn-empty (never panic).
        fs::write(&path, br#"{"version":1,"entries":[]}"#).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let unsafe_store = IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60));
        assert!(unsafe_store.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_get_and_insert() {
        let dir = tmp_dir("concurrent");
        let path = dir.join(IDEMPOTENCY_FILENAME);
        let store = Arc::new(IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60)));
        let mut handles = Vec::new();
        for t in 0..4 {
            let s = Arc::clone(&store);
            handles.push(std::thread::spawn(move || {
                let p = tok(&format!("thread-{t}"));
                for i in 0..10 {
                    let k = format!("key-{t}-{i}");
                    s.insert(&p, "session.create", &k, json!({ "t": t, "i": i }));
                    assert_eq!(s.get(&p, "session.create", &k), Some(json!({"t": t, "i": i})));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(store.len(), 40);
        let reopened = IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60));
        assert_eq!(reopened.len(), 40);
        for t in 0..4 {
            for i in 0..10 {
                assert_eq!(
                    reopened.get(&tok(&format!("thread-{t}")), "session.create", &format!("key-{t}-{i}")),
                    Some(json!({"t": t, "i": i}))
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_starts_map_survives_restart() {
        let dir = tmp_dir("recent");
        let path = dir.join(IDEMPOTENCY_FILENAME);
        let store = Arc::new(IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60)));
        let mut map = RecentStartsMap::new(Arc::clone(&store));
        map.insert("rid-1".into(), (Instant::now(), json!({"ok": true})));
        assert_eq!(map.get("rid-1").map(|(_, v)| v.clone()), Some(json!({"ok": true})));

        let store2 = Arc::new(IdempotencyStore::with_ttl(path.clone(), Duration::from_secs(60)));
        let mut map2 = RecentStartsMap::new(store2);
        map2.retain(|_, (ts, _)| ts.elapsed() < Duration::from_secs(15));
        assert_eq!(map2.get("rid-1").map(|(_, v)| v.clone()), Some(json!({"ok": true})));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_key_message_is_preserved() {
        let expected = "idempotency_key must be 1..=128 bytes with no control characters";
        assert_eq!(IdempotencyStore::validate_key("").unwrap_err().message, expected);
        let long = "a".repeat(IDEMPOTENCY_KEY_MAX_BYTES + 1);
        assert_eq!(IdempotencyStore::validate_key(&long).unwrap_err().message, expected);
        assert_eq!(IdempotencyStore::validate_key("ok\n").unwrap_err().message, expected);
        assert!(IdempotencyStore::validate_key("valid-key_1").is_ok());
    }

    #[test]
    fn ttl_env_override_and_clamping() {
        let default = Duration::from_secs(IDEMPOTENCY_TTL_SECS.clamp(MIN_TTL_SECS, MAX_TTL_SECS));
        assert_eq!(parse_ttl_env(None), default);
        assert_eq!(parse_ttl_env(Some("5")), Duration::from_secs(5));
        assert_eq!(parse_ttl_env(Some("0")), Duration::from_secs(1));
        assert_eq!(parse_ttl_env(Some("99999")), Duration::from_secs(3600));
        assert_eq!(parse_ttl_env(Some("not-a-number")), default);
    }

    #[test]
    fn principal_namespaces_are_distinct() {
        let n1 = NodeId::from("node-a");
        let n2 = NodeId::from("node-b");
        let a = principal_method_namespace(&PrincipalIdentity::Node { node_id: n1.clone() }, "session.create");
        let b = principal_method_namespace(&PrincipalIdentity::Relayed { node_id: n1, uid: 1 }, "session.create");
        let c = principal_method_namespace(&PrincipalIdentity::Peer { uid: 1 }, "session.create");
        let d = principal_method_namespace(&PrincipalIdentity::Token { token_id: "x|y".into() }, "session.create");
        let e = principal_method_namespace(&PrincipalIdentity::Node { node_id: n2 }, "session.create");
        let all = [a, b, c, d, e];
        for i in 0..all.len() {
            for j in (i + 1)..all.len() {
                assert_ne!(all[i], all[j], "namespaces must not collide");
            }
        }
        assert_ne!(all[0], principal_method_namespace(
            &PrincipalIdentity::Node { node_id: NodeId::from("node-a") },
            "session.new_window"
        ));
    }
}
