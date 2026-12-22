//! Runtime persistence manager for `object_model.json` wrapping [`BootedStore`],
//! [`FlushTracker`], and a single writer lock with [`StoreFile`] capture-generation
//! fencing.
//!
//! Lock hierarchy (strict, never inverted):
//! 1. `store_lock` (`Mutex<ModelStoreInner>`)
//! 2. `writer_lock` (`Arc<Mutex<StoreFile>>`)
//!
//! Background writes serialize under `store_lock`, release `store_lock`, write and
//! fsync their temporary file off-lock, acquire `writer_lock` only for the rename
//! check (`StoreFile::may_rename`), release `writer_lock`, and then re-acquire
//! `store_lock` briefly to update `FlushTracker`. Synchronous writes hold
//! `store_lock` across the copy-mutate-write-rename-swap sequence so a failed disk
//! write leaves in-memory state and tracker completely unchanged (atomic rollback).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use kore_proto::fs_sec::{ensure_private_dir, verify_private_file};
use kore_proto::object_model::{
    BlockId, BootedStore, FlushAction, FlushTracker, HomeListReconciliation, LocalPty, NodeId,
    ObjectModelStore, StoreChange, StoreFile, WriteTicket, STORE_SCHEMA_VERSION,
};
use tracing::warn;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const OBJECT_MODEL_FILENAME: &str = "object_model.json";

pub fn object_model_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(OBJECT_MODEL_FILENAME)
}

/// Step 1 of boot: load and strictly validate an existing `object_model.json`
/// BEFORE touching any shim or mutating any file on disk.
pub fn load_existing_store(path: &Path) -> Result<Option<ObjectModelStore>> {
    if !path.exists() {
        return Ok(None);
    }
    verify_private_file(path)
        .with_context(|| format!("verify object model store {}", path.display()))?;
    let raw = fs::read(path)
        .with_context(|| format!("read object model store {}", path.display()))?;
    let store: ObjectModelStore = serde_json::from_slice(&raw)
        .with_context(|| format!("parse object model store {}", path.display()))?;
    if store.schema != STORE_SCHEMA_VERSION {
        bail!(
            "unsupported object_model.json schema {} (expected {STORE_SCHEMA_VERSION})",
            store.schema
        );
    }
    if let Err(violation) = store.check_invariants() {
        bail!("object_model.json invariant violation: {violation}");
    }
    Ok(Some(store))
}

fn write_temp_0600(target_path: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let parent = target_path
        .parent()
        .ok_or_else(|| anyhow!("object_model path has no parent: {}", target_path.display()))?;
    ensure_private_dir(parent)?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = target_path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    let res = (|| -> Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("create temp file {}", tmp.display()))?;
        f.write_all(bytes)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(tmp)
}

fn sync_parent_dir(target_path: &Path) {
    if let Some(parent) = target_path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

/// Write `bytes` to a private temp file and atomically rename it into `target_path`
/// under `writer_lock` only if `StoreFile::may_rename(&ticket)` allows it.
///
/// Run synchronous disk I/O (`fsync` + `rename`) via `tokio::task::block_in_place`
/// when executing on a multi-threaded Tokio worker so other async tasks (WS pumps,
/// RPCs, heartbeats) are never stalled by disk flushes; falls back inline on
/// single-threaded runtimes or non-Tokio threads.
#[inline]
fn run_blocking_io<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

/// Returns `Ok(true)` if renamed into place, `Ok(false)` if superseded by a newer
/// capture generation (temp file already removed).
fn commit_bytes_fenced(
    target_path: &Path,
    bytes: &[u8],
    writer_lock: &Mutex<StoreFile>,
    ticket: &WriteTicket,
) -> Result<bool> {
    run_blocking_io(|| {
        let tmp = write_temp_0600(target_path, bytes)?;
        let mut store_file = writer_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !store_file.may_rename(ticket) {
            drop(store_file);
            let _ = fs::remove_file(&tmp);
            return Ok(false);
        }
        if let Err(e) = fs::rename(&tmp, target_path) {
            drop(store_file);
            let _ = fs::remove_file(&tmp);
            return Err(anyhow::Error::new(e).context(format!(
                "rename {} -> {}",
                tmp.display(),
                target_path.display()
            )));
        }
        sync_parent_dir(target_path);
        store_file.renamed(ticket);
        Ok(true)
    })
}

/// Write an [`ObjectModelStore`] during boot step 6 (`BootedStore::persist_restored`)
/// through the shared `StoreFile` writer lock so initial boot establishes generation 1.
pub fn write_boot_store(
    target_path: &Path,
    store: &ObjectModelStore,
    writer_lock: &Mutex<StoreFile>,
    tracker: &mut FlushTracker,
) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(store)?;
    let ticket = tracker.begin_write();
    match commit_bytes_fenced(target_path, &bytes, writer_lock, &ticket) {
        Ok(true) => {
            tracker.finish_write(ticket);
            Ok(())
        }
        Ok(false) => {
            tracker.superseded(ticket);
            Ok(())
        }
        Err(e) => {
            tracker.abandon_write(ticket);
            Err(e)
        }
    }
}

struct ModelStoreInner {
    booted: BootedStore,
    tracker: FlushTracker,
    local_ptys: BTreeMap<BlockId, LocalPty>,
    foreign: Vec<(BlockId, NodeId)>,
}

/// Thread-safe runtime store for `object_model.json`.
pub struct ModelStore {
    path: PathBuf,
    inner: Arc<Mutex<ModelStoreInner>>,
    writer_lock: Arc<Mutex<StoreFile>>,
}

impl ModelStore {
    pub fn from_booted(
        path: PathBuf,
        booted: BootedStore,
        local_ptys: BTreeMap<BlockId, LocalPty>,
        foreign: Vec<(BlockId, NodeId)>,
        writer_lock: Arc<Mutex<StoreFile>>,
        tracker: FlushTracker,
    ) -> Self {
        Self {
            path,
            inner: Arc::new(Mutex::new(ModelStoreInner {
                booted,
                tracker,
                local_ptys,
                foreign,
            })),
            writer_lock,
        }
    }

    /// Construct an empty bootstrapped `ModelStore` at `path` (used by unit tests
    /// or `DaemonState::new` when `boot::boot_v2_1` was not called).
    pub fn empty_at(
        path: PathBuf,
        host_id: kore_proto::object_model::HostId,
        node_id: NodeId,
    ) -> Self {
        let mut local = BTreeMap::new();
        let booted = ObjectModelStore::new(host_id, node_id)
            .reconcile_boot(&local)
            .applied(&mut local);
        Self::from_booted(
            path,
            booted,
            local,
            Vec::new(),
            Arc::new(Mutex::new(StoreFile::default())),
            FlushTracker::default(),
        )
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run a read closure while holding `store_lock` (required by Ordering Rule 2
    /// so reads and queuing their WS responses/events are atomic with respect to
    /// object-model mutations).
    pub fn read_locked<R, F>(&self, f: F) -> R
    where
        F: FnOnce(&ObjectModelStore) -> R,
    {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(g.booted.store())
    }

    /// Atomically mutate, check invariants, persist per [`StoreChange`] / [`FlushTracker`],
    /// swap in memory ONLY if disk persistence succeeded, and run `on_committed`
    /// while STILL holding `store_lock` (Ordering Rule 2).
    ///
    /// On `Err(RpcError)` from `mutate`, or on invariant/disk failure, in-memory state
    /// and `FlushTracker` remain completely untouched and `on_committed` is NOT called;
    /// instead `on_err` runs under `store_lock` (for WS `ResponseFrame` enqueueing).
    pub fn mutate_and_commit<R, M, C, E>(
        &self,
        change: StoreChange,
        mutate: M,
        on_committed: C,
        on_err: E,
    ) -> Result<R, kore_proto::object_model::RpcError>
    where
        M: FnOnce(&mut ObjectModelStore) -> Result<R, kore_proto::object_model::RpcError>,
        C: FnOnce(&ObjectModelStore, &R),
        E: FnOnce(&kore_proto::object_model::RpcError),
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut booted_copy = g.booted.clone();
        let mut tracker_copy = g.tracker;

        let out = match mutate(booted_copy.store_mut()) {
            Ok(v) => v,
            Err(err) => {
                on_err(&err);
                return Err(err);
            }
        };

        if booted_copy.store() == g.booted.store() {
            // No-op mutation (e.g. identical `session.set_block_config` or focus):
            // skip disk fsync while still emitting the atomic WS response under store_lock.
            on_committed(g.booted.store(), &out);
            return Ok(out);
        }

        if let Err(violation) = booted_copy.store().check_invariants() {
            let err = kore_proto::object_model::RpcError::new(
                kore_proto::object_model::ErrorCode::Internal,
                format!("store invariant violation after mutation: {violation}"),
            );
            on_err(&err);
            return Err(err);
        }

        let action = tracker_copy.record(change);
        let need_sync = matches!(change, StoreChange::Unrevisioned | StoreChange::SyncRevision)
            || action == FlushAction::Sync;

        if need_sync {
            let ticket = tracker_copy.begin_write();
            let bytes = match serde_json::to_vec_pretty(booted_copy.store()) {
                Ok(b) => b,
                Err(e) => {
                    let err = kore_proto::object_model::RpcError::new(
                        kore_proto::object_model::ErrorCode::Internal,
                        format!("serialize object_model.json: {e}"),
                    );
                    on_err(&err);
                    return Err(err);
                }
            };
            match commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket) {
                Ok(true) => tracker_copy.finish_write(ticket),
                Ok(false) => tracker_copy.superseded(ticket),
                Err(e) => {
                    let err = kore_proto::object_model::RpcError::new(
                        kore_proto::object_model::ErrorCode::Internal,
                        format!("persist object_model.json: {e}"),
                    );
                    on_err(&err);
                    return Err(err);
                }
            }
            g.booted = booted_copy;
            g.tracker = tracker_copy;
            on_committed(g.booted.store(), &out);
            return Ok(out);
        }

        g.booted = booted_copy;
        g.tracker = tracker_copy;
        on_committed(g.booted.store(), &out);

        if action == FlushAction::Background {
            let ticket = g.tracker.begin_write();
            if let Ok(bytes) = serde_json::to_vec_pretty(g.booted.store()) {
                let path = self.path.clone();
                let writer_lock = Arc::clone(&self.writer_lock);
                let inner = Arc::clone(&self.inner);
                drop(g);
                tokio::task::spawn_blocking(move || {
                    match commit_bytes_fenced(&path, &bytes, &writer_lock, &ticket) {
                        Ok(true) => {
                            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                            g.tracker.finish_write(ticket);
                        }
                        Ok(false) => {
                            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                            g.tracker.superseded(ticket);
                        }
                        Err(e) => {
                            warn!(path = %path.display(), error = %e, "background object_model.json flush failed");
                            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                            g.tracker.abandon_write(ticket);
                        }
                    }
                });
            }
        }
        Ok(out)
    }

    /// Snapshot the current [`ObjectModelStore`] under `store_lock`.
    pub fn snapshot(&self) -> ObjectModelStore {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .booted
            .store()
            .clone()
    }

    /// Number of foreign PTYs/checkpoints preserved from absent home daemons.
    pub fn foreign_blocks(&self) -> Vec<(BlockId, NodeId)> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .foreign
            .clone()
    }

    /// Remove reaped foreign entries for `home` after `kore daemon reap --home`.
    pub fn clear_foreign_for_home(&self, home: &NodeId) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.foreign.retain(|(_, h)| h != home);
        g.local_ptys.retain(|_, pty| pty.home() != Some(home));
    }

    /// Update the tracked `local_ptys` inventory entry for a single block (e.g.
    /// when a local PTY is created, exited, or reaped at runtime).
    pub fn set_local_pty(&self, id: BlockId, pty: Option<LocalPty>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match pty {
            Some(entry) => {
                g.local_ptys.insert(id, entry);
            }
            None => {
                g.local_ptys.remove(&id);
            }
        }
    }

    /// Apply a mutation requiring synchronous persistence (`StoreChange::Unrevisioned`
    /// or `StoreChange::SyncRevision`).
    ///
    /// Mutates a clone of `BootedStore` + `FlushTracker`, checks invariants,
    /// writes and renames `object_model.json` while holding `store_lock`, and
    /// swaps both in ONLY if disk persistence succeeded. Any failure leaves
    /// in-memory state untouched.
    pub fn mutate_sync<R, F>(&self, change: StoreChange, mutate: F) -> Result<R>
    where
        F: FnOnce(&mut ObjectModelStore) -> Result<R>,
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut booted_copy = g.booted.clone();
        let mut tracker_copy = g.tracker;
        let out = mutate(booted_copy.store_mut())?;
        if let Err(violation) = booted_copy.store().check_invariants() {
            bail!("store invariant violation after mutation: {violation}");
        }
        let _ = tracker_copy.record(change);
        let ticket = tracker_copy.begin_write();
        let bytes = serde_json::to_vec_pretty(booted_copy.store())?;
        let renamed = commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket)?;
        if renamed {
            tracker_copy.finish_write(ticket);
        } else {
            tracker_copy.superseded(ticket);
        }
        g.booted = booted_copy;
        g.tracker = tracker_copy;
        Ok(out)
    }

    /// Apply a layout-only revisioned mutation (`StoreChange::Revision`).
    ///
    /// Honors [`FlushTracker`]:
    /// - `FlushAction::None`: keeps in-memory only.
    /// - `FlushAction::Background`: captures JSON under `store_lock` and spawns a
    ///   blocking write fenced by `StoreFile::may_rename` so a slower background
    ///   write never overwrites a newer synchronous write.
    /// - `FlushAction::Sync`: writes synchronously under `store_lock` with rollback
    ///   (triggered at `REVISION_RESTORE_JUMP - 1` unwritten revisions).
    pub fn mutate_revision<R, F>(&self, mutate: F) -> Result<R>
    where
        F: FnOnce(&mut ObjectModelStore) -> Result<R>,
    {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut tracker_preview = g.tracker;
        let action = tracker_preview.record(StoreChange::Revision);
        if action == FlushAction::Sync {
            let mut booted_copy = g.booted.clone();
            let out = mutate(booted_copy.store_mut())?;
            if let Err(violation) = booted_copy.store().check_invariants() {
                bail!("store invariant violation after revision mutation: {violation}");
            }
            let ticket = tracker_preview.begin_write();
            let bytes = serde_json::to_vec_pretty(booted_copy.store())?;
            let renamed = commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket)?;
            if renamed {
                tracker_preview.finish_write(ticket);
            } else {
                tracker_preview.superseded(ticket);
            }
            g.booted = booted_copy;
            g.tracker = tracker_preview;
            return Ok(out);
        }

        let mut booted_copy = g.booted.clone();
        let out = mutate(booted_copy.store_mut())?;
        if let Err(violation) = booted_copy.store().check_invariants() {
            bail!("store invariant violation after revision mutation: {violation}");
        }
        g.booted = booted_copy;
        g.tracker = tracker_preview;

        if action == FlushAction::Background {
            let ticket = g.tracker.begin_write();
            let bytes = serde_json::to_vec_pretty(g.booted.store())?;
            let path = self.path.clone();
            let writer_lock = Arc::clone(&self.writer_lock);
            let inner = Arc::clone(&self.inner);
            drop(g);
            tokio::task::spawn_blocking(move || {
                match commit_bytes_fenced(&path, &bytes, &writer_lock, &ticket) {
                    Ok(true) => {
                        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.tracker.finish_write(ticket);
                    }
                    Ok(false) => {
                        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.tracker.superseded(ticket);
                    }
                    Err(e) => {
                        warn!(path = %path.display(), error = %e, "background object_model.json flush failed");
                        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.tracker.abandon_write(ticket);
                    }
                }
            });
        }
        Ok(out)
    }

    /// Boot step 5: process a home daemon's block list against this node's
    /// [`BootedStore`] and live `local_ptys` map.
    pub fn reconcile_home_list(
        &self,
        home: &NodeId,
        listed: &BTreeSet<BlockId>,
    ) -> HomeListReconciliation {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let inner = &mut *g;
        let rec = inner
            .booted
            .reconcile_home_list(home, listed, &mut inner.local_ptys);
        inner.foreign.retain(|(bid, h)| {
            if h != home {
                return true;
            }
            !rec.reap.contains(bid) && !rec.delete_checkpoints.contains(bid)
        });
        rec
    }

    /// Force-flush the current store synchronously (e.g. on graceful shutdown).
    pub fn flush_sync(&self) -> Result<()> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut tracker_copy = g.tracker;
        let ticket = tracker_copy.begin_write();
        let bytes = serde_json::to_vec_pretty(g.booted.store())?;
        let renamed = commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket)?;
        if renamed {
            tracker_copy.finish_write(ticket);
        } else {
            tracker_copy.superseded(ticket);
        }
        g.tracker = tracker_copy;
        Ok(())
    }

    pub fn unwritten_revisions(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tracker
            .unwritten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::object_model::{
        HostId, SessionEntity, SessionId, REVISION_FLUSH_EVERY, REVISION_RESTORE_JUMP,
    };
    use uuid::Uuid;

    fn tmp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "kore-ms-{tag}-{}-{}",
            std::process::id(),
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        ensure_private_dir(&p).unwrap();
        p
    }

    fn make_booted_store(dir: &Path) -> ModelStore {
        let mut local = BTreeMap::new();
        let store = ObjectModelStore::new(HostId::from("h-1"), NodeId::from("n-1"));
        let pending = store.reconcile_boot(&local);
        let booted = pending.applied(&mut local);
        let writer_lock = Arc::new(Mutex::new(StoreFile::default()));
        let mut tracker = FlushTracker::default();
        let path = object_model_path(dir);
        let booted = booted
            .persist_restored(|s| write_boot_store(&path, s, &writer_lock, &mut tracker))
            .unwrap();
        ModelStore::from_booted(path, booted, local, Vec::new(), writer_lock, tracker)
    }

    #[test]
    fn sync_write_failure_rolls_back_in_memory_store_and_tracker() {
        let dir = tmp_dir("rollback");
        let ms = make_booted_store(&dir);
        // Replace target path with a directory so atomic rename fails deterministically.
        fs::remove_file(ms.path()).unwrap();
        fs::create_dir(ms.path()).unwrap();

        let err = ms.mutate_sync(StoreChange::Unrevisioned, |s| {
            s.sessions.push(SessionEntity {
                session_id: SessionId::new("session:01900000-0000-7000-8000-000000000001"),
                label: "will-rollback".into(),
                auto_label: "will-rollback".into(),
                revision: 1,
                active_window_id: None,
                windows: Vec::new(),
                detached_block_ids: Vec::new(),
            });
            Ok(())
        });
        assert!(err.is_err(), "rename onto directory must fail");
        assert!(
            ms.snapshot().sessions.is_empty(),
            "failed sync write must leave in-memory store untouched"
        );
        assert_eq!(ms.unwritten_revisions(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn superseded_background_write_drops_stale_rename() {
        let dir = tmp_dir("fenced");
        let path = object_model_path(&dir);
        let writer_lock = Arc::new(Mutex::new(StoreFile::default()));
        let mut tracker = FlushTracker::default();

        // Capture generation 1 (stale background write), then capture + commit generation 2 (sync write).
        let stale_ticket = tracker.begin_write();
        let sync_ticket = tracker.begin_write();
        let sync_store = ObjectModelStore::new(HostId::from("h-sync"), NodeId::from("n-sync"));
        let sync_bytes = serde_json::to_vec_pretty(&sync_store).unwrap();
        assert!(commit_bytes_fenced(&path, &sync_bytes, &writer_lock, &sync_ticket).unwrap());
        tracker.finish_write(sync_ticket);

        // Now the slower stale background capture tries to rename -> MUST be rejected!
        let stale_store = ObjectModelStore::new(HostId::from("h-stale"), NodeId::from("n-stale"));
        let stale_bytes = serde_json::to_vec_pretty(&stale_store).unwrap();
        assert!(
            !commit_bytes_fenced(&path, &stale_bytes, &writer_lock, &stale_ticket).unwrap(),
            "stale generation must not overwrite newer sync capture"
        );
        tracker.superseded(stale_ticket);

        let loaded = load_existing_store(&path).unwrap().unwrap();
        assert_eq!(loaded.host_id.0.as_str(), "h-sync");
        // Verify no stray .tmp files were left behind.
        let leftover: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftover.is_empty(), "superseded temp file must be removed");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn revision_thresholds_trigger_background_and_sync_flushes() {
        let dir = tmp_dir("thresh");
        let ms = make_booted_store(&dir);
        ms.mutate_sync(StoreChange::Unrevisioned, |s| {
            s.sessions.push(SessionEntity {
                session_id: SessionId::new("session:01900000-0000-7000-8000-000000000002"),
                label: "default".into(),
                auto_label: "default".into(),
                revision: 1,
                active_window_id: None,
                windows: Vec::new(),
                detached_block_ids: Vec::new(),
            });
            Ok(())
        })
        .unwrap();

        for _ in 0..REVISION_FLUSH_EVERY {
            ms.mutate_revision(|s| {
                s.sessions[0].revision += 1;
                Ok(())
            })
            .unwrap();
        }
        // Wait briefly for the spawned background flush at REVISION_FLUSH_EVERY to land.
        for _ in 0..50 {
            if ms.unwritten_revisions() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(ms.unwritten_revisions(), 0);
        let on_disk = load_existing_store(ms.path()).unwrap().unwrap();
        assert_eq!(on_disk.sessions[0].revision, 1 + REVISION_FLUSH_EVERY);

        // Verify sync flush fires cleanly before REVISION_RESTORE_JUMP even if background is blocked.
        let _hold_writer = ms.writer_lock.lock().unwrap();
        drop(_hold_writer);
        for _ in 0..REVISION_RESTORE_JUMP {
            ms.mutate_revision(|s| {
                s.sessions[0].revision += 1;
                Ok(())
            })
            .unwrap();
        }
        for _ in 0..50 {
            if ms.unwritten_revisions() == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(ms.unwritten_revisions() < REVISION_RESTORE_JUMP);
        let _ = fs::remove_dir_all(&dir);
    }
}
