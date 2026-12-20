//! Persistent v2.1 host list store (`hosts.list`, `hosts.put`, `hosts.remove`,
//! `server.config_reload`) (`PROTOCOL_V2.md` §Multi-node federation, §Kore surface).
//!
//! Rules:
//! - Stored atomically (`0600`) in `<runtime_dir>/hosts.json`, capped at 1 MiB (`too_large`).
//! - Labels: trimmed, 1..=64 chars, no control chars, unique ignoring case (`conflict`).
//! - `hosts.put` drops `source`, `online`, `node_id` (`HostEntry::as_stored`), preserves
//!   unknown `extra` fields, and sets server `updated_at`.
//! - List sorted by label (case-insensitive, tie-break by id).
//! - Hash is deterministic SHA-256 hex over sorted `as_stored()` entries (so `online`,
//!   `node_id`, and `updated_at` changes never alter the hash).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use kore_proto::fs_sec::{ensure_private_dir, verify_private_file};
use kore_proto::object_model::{
    validate_label, ErrorCode, HostEntry, HostEntryId, HostsListResponse, HostsPutResponse,
    HostsRemoveResponse, RpcError, MAX_MESSAGE_BYTES,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::event_bus::rfc3339_now;
use crate::identity::mint_uuid_v7;

pub const HOST_LABEL_MAX_CHARS: usize = 64;
const HOSTS_FILENAME: &str = "hosts.json";
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct HostsInner {
    hosts: Vec<HostEntry>,
    hash: String,
    broken_error: Option<String>,
}

/// Thread-safe persistent store for `hosts.*` RPCs.
#[derive(Clone)]
pub struct HostsStore {
    path: PathBuf,
    inner: Arc<Mutex<HostsInner>>,
}

fn compute_hosts_hash(hosts: &[HostEntry]) -> String {
    let mut stored: Vec<HostEntry> = hosts.iter().map(HostEntry::as_stored).collect();
    stored.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    let bytes = serde_json::to_vec(&stored).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn sort_hosts(hosts: &mut [HostEntry]) {
    hosts.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn write_atomic_0600(path: &Path, bytes: &[u8]) -> Result<(), RpcError> {
    let parent = path
        .parent()
        .ok_or_else(|| RpcError::new(ErrorCode::Internal, "hosts store has no parent dir"))?;
    ensure_private_dir(parent)
        .map_err(|e| RpcError::new(ErrorCode::Internal, format!("ensure dir: {e}")))?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(RpcError::new(
            ErrorCode::Internal,
            format!("write hosts store: {e}"),
        ));
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(RpcError::new(
            ErrorCode::Internal,
            format!("rename hosts store: {e}"),
        ));
    }
    Ok(())
}

impl HostsStore {
    pub fn open(runtime_dir: &Path) -> Self {
        let path = runtime_dir.join(HOSTS_FILENAME);
        let (hosts, broken_error) = Self::read_from_disk(&path);
        let hash = compute_hosts_hash(&hosts);
        Self {
            path,
            inner: Arc::new(Mutex::new(HostsInner {
                hosts,
                hash,
                broken_error,
            })),
        }
    }

    fn read_from_disk(path: &Path) -> (Vec<HostEntry>, Option<String>) {
        if !path.exists() {
            return (Vec::new(), None);
        }
        if let Err(e) = verify_private_file(path) {
            return (Vec::new(), Some(format!("hosts store permission check failed: {e}")));
        }
        match fs::read(path) {
            Ok(raw) => match serde_json::from_slice::<Vec<HostEntry>>(&raw) {
                Ok(mut list) => {
                    sort_hosts(&mut list);
                    (list, None)
                }
                Err(e) => (Vec::new(), Some(format!("corrupt hosts.json: {e}"))),
            },
            Err(e) => (Vec::new(), Some(format!("read hosts.json: {e}"))),
        }
    }

    pub fn hash(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .hash
            .clone()
    }

    pub fn list(&self) -> Result<HostsListResponse, RpcError> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref err) = g.broken_error {
            return Err(RpcError::new(ErrorCode::Conflict, err.clone()));
        }
        Ok(HostsListResponse {
            hosts: g.hosts.clone(),
            hash: g.hash.clone(),
            diagnostics: Vec::new(),
        })
    }

    /// Put (insert or update) one host entry. Returns `(response, changed)`.
    pub fn put(&self, incoming: HostEntry) -> Result<(HostsPutResponse, bool), RpcError> {
        let label = validate_label(&incoming.label, HOST_LABEL_MAX_CHARS)
            .map_err(|e| RpcError::new(ErrorCode::BadRequest, e))?;
        if label.is_empty() {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "host label must not be empty",
            ));
        }
        if incoming.endpoints.is_empty()
            || incoming
                .endpoints
                .iter()
                .any(|ep| ep.trim().is_empty() || ep.chars().any(char::is_control))
        {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "host must have at least one non-empty endpoint without control characters",
            ));
        }

        let id = match incoming.id {
            Some(ref id) => {
                if !id.is_well_formed() {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("malformed host id {id}"),
                    ));
                }
                id.clone()
            }
            None => HostEntryId::from_uuid(mint_uuid_v7()),
        };

        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref err) = g.broken_error {
            return Err(RpcError::new(ErrorCode::Conflict, err.clone()));
        }

        // Duplicate label ignoring case (excluding the same id on update) -> conflict
        let label_lower = label.to_lowercase();
        if g.hosts.iter().any(|h| {
            h.id.as_ref() != Some(&id) && h.label.to_lowercase() == label_lower
        }) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("duplicate host label {label:?}"),
            ));
        }

        // Normalize stored shape: drop source, online, node_id; set id, label, updated_at.
        let mut stored = incoming.as_stored();
        stored.id = Some(id.clone());
        stored.label = label;

        let existing_idx = g.hosts.iter().position(|h| h.id.as_ref() == Some(&id));
        if let Some(idx) = existing_idx {
            if g.hosts[idx].as_stored() == stored {
                return Ok((
                    HostsPutResponse {
                        host: g.hosts[idx].clone(),
                        hash: g.hash.clone(),
                    },
                    false,
                ));
            }
        }

        stored.updated_at = Some(rfc3339_now());
        let mut next_hosts = g.hosts.clone();
        if let Some(idx) = existing_idx {
            next_hosts[idx] = stored.clone();
        } else {
            next_hosts.push(stored.clone());
        }
        sort_hosts(&mut next_hosts);

        let bytes = serde_json::to_vec_pretty(&next_hosts)
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        if bytes.len() > MAX_MESSAGE_BYTES {
            return Err(RpcError::new(
                ErrorCode::TooLarge,
                "hosts store would exceed 1 MiB limit",
            ));
        }
        write_atomic_0600(&self.path, &bytes)?;

        let next_hash = compute_hosts_hash(&next_hosts);
        let changed = next_hash != g.hash || existing_idx.is_none();
        g.hosts = next_hosts;
        g.hash = next_hash.clone();
        Ok((
            HostsPutResponse {
                host: stored,
                hash: next_hash,
            },
            changed,
        ))
    }

    /// Remove a host entry by `id`. Absent `id` or unknown host returns `removed: false` (no error).
    pub fn remove(
        &self,
        id: Option<&HostEntryId>,
    ) -> Result<(HostsRemoveResponse, bool), RpcError> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref err) = g.broken_error {
            return Err(RpcError::new(ErrorCode::Conflict, err.clone()));
        }
        let Some(id) = id else {
            return Ok((
                HostsRemoveResponse {
                    removed: false,
                    hash: g.hash.clone(),
                },
                false,
            ));
        };
        if !id.is_well_formed() {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("malformed host id {id}"),
            ));
        }
        let Some(idx) = g.hosts.iter().position(|h| h.id.as_ref() == Some(id)) else {
            return Ok((
                HostsRemoveResponse {
                    removed: false,
                    hash: g.hash.clone(),
                },
                false,
            ));
        };

        let mut next_hosts = g.hosts.clone();
        next_hosts.remove(idx);
        let bytes = serde_json::to_vec_pretty(&next_hosts)
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
        write_atomic_0600(&self.path, &bytes)?;

        let next_hash = compute_hosts_hash(&next_hosts);
        g.hosts = next_hosts;
        g.hash = next_hash.clone();
        Ok((
            HostsRemoveResponse {
                removed: true,
                hash: next_hash,
            },
            true,
        ))
    }

    /// Reload `hosts.json` from disk (for `server.config_reload`).
    /// Never fails the call on a corrupt file; returns `(diagnostics, hash, hash_changed)`.
    pub fn reload_from_disk(&self) -> (Vec<Value>, String, bool) {
        let (loaded, err) = Self::read_from_disk(&self.path);
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(msg) = err {
            g.broken_error = Some(msg.clone());
            let diag = vec![json!({
                "severity": "error",
                "source": self.path.display().to_string(),
                "message": msg,
            })];
            return (diag, g.hash.clone(), false);
        }
        let next_hash = compute_hosts_hash(&loaded);
        let changed = next_hash != g.hash;
        g.hosts = loaded;
        g.hash = next_hash.clone();
        g.broken_error = None;
        (Vec::new(), next_hash, changed)
    }
}
