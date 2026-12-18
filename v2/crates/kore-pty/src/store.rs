//! Host-local atomic `0600` VtStore checkpoints (`KORESNP1` + metadata JSON).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use kore_proto::model::PaneSize;
use kore_proto::snapshot::ViewportSnapshot;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBlockMeta {
    pub id: String,
    pub name: String,
    pub session_id: String,
    pub cwd: String,
    pub command: Vec<String>,
    pub provider: String,
    pub size: PaneSize,
    pub checkpoint_seq: u64,
    pub created_at: u64,
    pub updated_at: u64,
}

pub struct VtStore {
    dir: PathBuf,
}

impl VtStore {
    pub fn open(runtime_dir: &Path) -> Result<Self> {
        let dir = runtime_dir.join("vt");
        fs::create_dir_all(&dir)?;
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

    fn write_atomic_0600(path: &Path, bytes: &[u8]) -> Result<()> {
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("open tmp {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.flush()?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn save(&self, meta: &StoredBlockMeta, snap: &ViewportSnapshot) -> Result<()> {
        let snap_bytes = snap.to_bytes(true)?;
        Self::write_atomic_0600(&self.snap_path(&meta.id), &snap_bytes)?;
        let meta_bytes = serde_json::to_vec_pretty(meta)?;
        Self::write_atomic_0600(&self.meta_path(&meta.id), &meta_bytes)?;
        Ok(())
    }

    pub fn load_all(&self) -> Vec<(StoredBlockMeta, Option<ViewportSnapshot>)> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for ent in entries.flatten() {
            let p = ent.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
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
