//! Host-local atomic `0600` VtStore checkpoints (`KORESNP1` + metadata JSON).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use kore_proto::model::PaneSize;
use kore_proto::snapshot::ViewportSnapshot;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::osc7577::ProgramResumeRecord;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBlockMeta {
    pub id: String,
    pub name: String,
    pub session_id: String,
    pub cwd: String,
    pub command: Vec<String>,
    pub provider: String,
    #[serde(default)]
    pub custom_title: String,
    #[serde(default)]
    pub title_source: String,
    pub size: PaneSize,
    pub checkpoint_seq: u64,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub resume_token: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume_records: Vec<ProgramResumeRecord>,
    /// `node_id` of the home daemon whose `object_model.json` owns this block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_node_id: Option<String>,
}

pub struct VtStore {
    dir: PathBuf,
}

impl VtStore {
    pub fn open(runtime_dir: &Path) -> Result<Self> {
        kore_proto::fs_sec::ensure_private_dir(runtime_dir)?;
        let dir = runtime_dir.join("vt");
        kore_proto::fs_sec::ensure_private_dir(&dir)?;
        Ok(Self { dir })
    }

    fn key_for(id: &str) -> String {
        let digest = Sha256::digest(id.as_bytes());
        digest[..8].iter().map(|b| format!("{b:02x}")).collect()
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.meta.json", Self::key_for(id)))
    }

    fn snap_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{}.koresnp", Self::key_for(id)))
    }

    fn rekeys_path(&self) -> PathBuf {
        self.dir.join("rekeys.json")
    }

    /// Load persistent `old_block_id -> new_block_id` re-key aliases (used when
    /// a running pre-v2.1 shim without `C2S_SET_META`, or a shim rejecting
    /// `SET_META`, could not update its internal ID in place).
    pub fn load_rekey_aliases(&self) -> BTreeMap<String, String> {
        let p = self.rekeys_path();
        if !p.exists() {
            return BTreeMap::new();
        }
        if kore_proto::fs_sec::verify_private_file(&p).is_err() {
            return BTreeMap::new();
        }
        fs::read(&p)
            .ok()
            .and_then(|b| serde_json::from_slice::<BTreeMap<String, String>>(&b).ok())
            .unwrap_or_default()
    }

    /// Persist `old_id -> new_id` atomically (`0600`), collapsing any transitive
    /// chain (`a -> old_id` becomes `a -> new_id`).
    pub fn record_rekey_alias(&self, old_id: &str, new_id: &str) -> Result<()> {
        if old_id == new_id {
            return Ok(());
        }
        let mut map = self.load_rekey_aliases();
        for v in map.values_mut() {
            if v == old_id {
                *v = new_id.to_string();
            }
        }
        map.insert(old_id.to_string(), new_id.to_string());
        let bytes = serde_json::to_vec_pretty(&map)?;
        Self::write_atomic_0600(&self.rekeys_path(), &bytes)
    }

    /// Remove any alias entries targeting or sourced from `id` when `id` is removed.
    pub fn remove_rekey_aliases_for(&self, id: &str) {
        let p = self.rekeys_path();
        if !p.exists() {
            return;
        }
        let mut map = self.load_rekey_aliases();
        let before = map.len();
        map.retain(|k, v| k != id && v != id);
        if map.len() != before {
            if map.is_empty() {
                let _ = fs::remove_file(&p);
            } else if let Ok(bytes) = serde_json::to_vec_pretty(&map) {
                let _ = Self::write_atomic_0600(&p, &bytes);
            }
        }
    }

    fn write_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
        let res = (|| -> Result<()> {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)
                .with_context(|| format!("open tmp {}", tmp.display()))?;
            f.write_all(bytes)?;
            f.sync_data()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if res.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        res
    }

    pub fn save(&self, meta: &StoredBlockMeta, snap: &ViewportSnapshot) -> Result<()> {
        let snap_bytes = snap.to_bytes(true)?;
        Self::write_atomic_0600(&self.snap_path(&meta.id), &snap_bytes)?;
        let meta_bytes = serde_json::to_vec_pretty(meta)?;
        Self::write_atomic_0600(&self.meta_path(&meta.id), &meta_bytes)?;
        Ok(())
    }

    /// Atomically persist updated `StoredBlockMeta` without rewriting `.koresnp`.
    pub fn save_meta_only(&self, meta: &StoredBlockMeta) -> Result<()> {
        let meta_bytes = serde_json::to_vec_pretty(meta)?;
        Self::write_atomic_0600(&self.meta_path(&meta.id), &meta_bytes)?;
        Ok(())
    }

    /// Re-key an existing checkpoint from `old_id` to `new_meta.id` atomically
    /// (writes new `.koresnp` + `.meta.json` before removing old files).
    pub fn rekey(&self, old_id: &str, new_meta: &StoredBlockMeta) -> Result<()> {
        if old_id == new_meta.id {
            return self.save_meta_only(new_meta);
        }
        if let Ok(snap_bytes) = fs::read(self.snap_path(old_id)) {
            Self::write_atomic_0600(&self.snap_path(&new_meta.id), &snap_bytes)?;
        }
        let meta_bytes = serde_json::to_vec_pretty(new_meta)?;
        Self::write_atomic_0600(&self.meta_path(&new_meta.id), &meta_bytes)?;
        self.remove(old_id);
        Ok(())
    }

    pub fn load_all(&self) -> Vec<(StoredBlockMeta, Option<ViewportSnapshot>)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for ent in entries.flatten() {
            let p = ent.path();
            if !p
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".meta.json"))
            {
                continue;
            }
            let Ok(raw) = fs::read(&p) else { continue };
            let Ok(meta) = serde_json::from_slice::<StoredBlockMeta>(&raw) else { continue };
            let snap = fs::read(self.snap_path(&meta.id))
                .ok()
                .and_then(|b| ViewportSnapshot::from_bytes(&b).ok());
            out.push((meta, snap));
        }
        out
    }

    pub fn remove(&self, id: &str) {
        let _ = fs::remove_file(self.meta_path(id));
        let _ = fs::remove_file(self.snap_path(id));
    }
}
