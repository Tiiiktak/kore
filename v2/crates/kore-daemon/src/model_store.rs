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
//!
//! Background flushes are coalesced (a "group commit"): at most one background
//! writer is in flight per [`ModelStore`]. Revision mutations that would ask for
//! another background write while one is already running mark a pending follow-up
//! instead of spawning a second writer; when the in-flight write reaches any
//! terminal outcome (renamed, superseded, or failed), the pending follow-up
//! captures the latest store under `store_lock` and flushes every revision that
//! accumulated in the meantime in one write/fsync.
//!
//! Every completed flush is recorded in a bounded in-memory ring
//! ([`ModelStore::flush_log`]), aggregated in [`ModelStore::flush_stats`], and
//! reported to [`crate::metrics`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use kore_proto::fs_sec::{ensure_private_dir, verify_private_file};
use kore_proto::object_model::{
    BlockId, BootedStore, FlushAction, FlushTracker, HomeListReconciliation, LocalPty, NodeId,
    ObjectModelStore, StoreChange, StoreFile, WriteTicket, REVISION_FLUSH_EVERY,
    STORE_SCHEMA_VERSION,
};
use serde::Serialize;
use tracing::warn;

use crate::metrics::{FlushKind, Metrics};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub const OBJECT_MODEL_FILENAME: &str = "object_model.json";

/// Maximum number of completed flush records retained in the in-memory ring.
pub const FLUSH_LOG_CAPACITY: usize = 256;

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

/// One completed `object_model.json` flush.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlushRecord {
    /// Monotonic completion sequence number (starts at 1 and survives ring wrap).
    pub seq: u64,
    /// `"sync"`, `"background"`, or `"shutdown"`.
    pub kind: &'static str,
    /// Wall-clock start of the flush in Unix milliseconds.
    pub started_unix_ms: u64,
    /// End-to-end flush duration in microseconds.
    pub duration_us: u64,
    /// Bytes persisted by this flush (0 when the write failed before completing).
    pub bytes: usize,
    /// Revisions captured by this flush.
    pub revisions: u64,
    /// True when this background flush folded revisions that accumulated while a
    /// previous background flush was still in flight.
    pub coalesced: bool,
}

/// Cumulative ModelStore flush totals plus live background-flush state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct FlushStats {
    /// Number of completed flush attempts across all kinds.
    pub flush_count: u64,
    /// Completed synchronous flushes (`mutate_sync`, `mutate_and_commit` sync path,
    /// `mutate_revision` sync jump).
    pub sync_flushes: u64,
    /// Completed background flushes (including coalesced follow-ups).
    pub background_flushes: u64,
    /// Completed shutdown flushes (`flush_sync`).
    pub shutdown_flushes: u64,
    /// Total bytes persisted by completed flushes.
    pub bytes_written: u64,
    /// Total revisions captured by completed flushes.
    pub revisions_written: u64,
    /// Completed background flushes that coalesced pending revisions.
    pub coalesced_flushes: u64,
    /// Background flush jobs started since construction.
    pub background_flushes_started: u64,
    /// Background flush requests folded into an already in-flight background flush.
    pub background_coalesced_requests: u64,
    /// True while one background flush is currently running.
    pub background_in_flight: bool,
    /// True when another background flush is scheduled to run once the in-flight one
    /// finishes.
    pub background_pending: bool,
}

#[derive(Debug, Default)]
struct BgFlushState {
    in_flight: bool,
    pending: bool,
}

struct ModelStoreInner {
    booted: BootedStore,
    tracker: FlushTracker,
    local_ptys: BTreeMap<BlockId, LocalPty>,
    foreign: Vec<(BlockId, NodeId)>,
    bg: BgFlushState,
    flush_log: VecDeque<FlushRecord>,
    next_flush_seq: u64,
    stats: FlushStats,
}

impl ModelStoreInner {
    fn push_flush_record(
        &mut self,
        kind: FlushKind,
        started_unix_ms: u64,
        duration: Duration,
        bytes: usize,
        revisions: u64,
        coalesced: bool,
    ) {
        self.next_flush_seq += 1;
        let record = FlushRecord {
            seq: self.next_flush_seq,
            kind: kind.as_str(),
            started_unix_ms,
            duration_us: u64::try_from(duration.as_micros()).unwrap_or(u64::MAX),
            bytes,
            revisions,
            coalesced,
        };
        if self.flush_log.len() >= FLUSH_LOG_CAPACITY {
            self.flush_log.pop_front();
        }
        self.flush_log.push_back(record);

        self.stats.flush_count += 1;
        match kind {
            FlushKind::Sync => self.stats.sync_flushes += 1,
            FlushKind::Background => self.stats.background_flushes += 1,
            FlushKind::Shutdown => self.stats.shutdown_flushes += 1,
        }
        self.stats.bytes_written += bytes as u64;
        self.stats.revisions_written += revisions;
        if coalesced {
            self.stats.coalesced_flushes += 1;
        }
    }
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn mutation_kind(change: StoreChange) -> &'static str {
    match change {
        StoreChange::Unrevisioned => "unrevisioned",
        StoreChange::SyncRevision => "sync_revision",
        StoreChange::Revision => "revision",
    }
}

fn record_flush_with_metrics(
    inner: &mut ModelStoreInner,
    metrics: &Metrics,
    kind: FlushKind,
    started_unix_ms: u64,
    duration: Duration,
    bytes: usize,
    revisions: u64,
    coalesced: bool,
) {
    inner.push_flush_record(kind, started_unix_ms, duration, bytes, revisions, coalesced);
    metrics.record_flush(kind, duration, bytes, revisions, coalesced);
}

/// Complete a fenced synchronous write: update the tracker copy and record the
/// completed flush (log, stats, metrics) for every terminal outcome.
fn finalize_fenced_write(
    inner: &mut ModelStoreInner,
    metrics: &Metrics,
    kind: FlushKind,
    started: Instant,
    started_unix_ms: u64,
    bytes_len: usize,
    revisions: u64,
    coalesced: bool,
    tracker: &mut FlushTracker,
    ticket: WriteTicket,
    result: Result<bool>,
) -> Result<bool> {
    let duration = started.elapsed();
    match result {
        Ok(true) => {
            tracker.finish_write(ticket);
            record_flush_with_metrics(
                inner,
                metrics,
                kind,
                started_unix_ms,
                duration,
                bytes_len,
                revisions,
                coalesced,
            );
            Ok(true)
        }
        Ok(false) => {
            tracker.superseded(ticket);
            record_flush_with_metrics(
                inner,
                metrics,
                kind,
                started_unix_ms,
                duration,
                bytes_len,
                revisions,
                coalesced,
            );
            Ok(false)
        }
        Err(e) => {
            tracker.abandon_write(ticket);
            record_flush_with_metrics(
                inner,
                metrics,
                kind,
                started_unix_ms,
                duration,
                0,
                revisions,
                coalesced,
            );
            Err(e)
        }
    }
}

enum BgOutcome {
    Committed,
    Superseded,
    Failed,
}

struct BgFlushJob {
    path: PathBuf,
    writer_lock: Arc<Mutex<StoreFile>>,
    inner: Arc<Mutex<ModelStoreInner>>,
    metrics: Arc<Metrics>,
    ticket: WriteTicket,
    bytes: Vec<u8>,
    revisions: u64,
    coalesced: bool,
    started: Instant,
    started_unix_ms: u64,
    handle: Option<tokio::runtime::Handle>,
}

/// Capture the current store for a background write. Caller must hold `store_lock`
/// and have verified that no background flush is in flight.
fn make_background_job(
    g: &mut ModelStoreInner,
    path: &Path,
    writer_lock: &Arc<Mutex<StoreFile>>,
    inner: &Arc<Mutex<ModelStoreInner>>,
    metrics: &Arc<Metrics>,
    coalesced: bool,
) -> Option<BgFlushJob> {
    let started = Instant::now();
    let started_unix_ms = unix_ms_now();
    let ticket = g.tracker.begin_write();
    let revisions = g.tracker.unwritten();
    match serde_json::to_vec_pretty(g.booted.store()) {
        Ok(bytes) => {
            g.bg.in_flight = true;
            g.bg.pending = false;
            g.stats.background_flushes_started += 1;
            Some(BgFlushJob {
                path: path.to_path_buf(),
                writer_lock: Arc::clone(writer_lock),
                inner: Arc::clone(inner),
                metrics: Arc::clone(metrics),
                ticket,
                bytes,
                revisions,
                coalesced,
                started,
                started_unix_ms,
                handle: None,
            })
        }
        Err(e) => {
            g.tracker.abandon_write(ticket);
            warn!(
                path = %path.display(),
                error = %e,
                "serialize object_model.json for background flush failed"
            );
            let duration = started.elapsed();
            record_flush_with_metrics(
                g,
                metrics,
                FlushKind::Background,
                started_unix_ms,
                duration,
                0,
                revisions,
                coalesced,
            );
            None
        }
    }
}

/// Request a background flush (called under `store_lock`). If one is already in
/// flight, fold this request into a pending follow-up instead of spawning another
/// writer.
fn request_background_flush(
    g: &mut ModelStoreInner,
    path: &Path,
    writer_lock: &Arc<Mutex<StoreFile>>,
    inner: &Arc<Mutex<ModelStoreInner>>,
    metrics: &Arc<Metrics>,
) -> Option<BgFlushJob> {
    if g.bg.in_flight {
        g.bg.pending = true;
        g.stats.background_coalesced_requests += 1;
        metrics.record_mutation("grouped");
        None
    } else {
        make_background_job(g, path, writer_lock, inner, metrics, false)
    }
}

fn launch_background_job(mut job: BgFlushJob) {
    let handle = match job.handle.clone() {
        Some(h) => Some(h),
        None => tokio::runtime::Handle::try_current().ok(),
    };
    match handle {
        Some(h) => {
            job.handle = Some(h.clone());
            h.spawn_blocking(move || run_background_job(job));
        }
        None => {
            job.handle = None;
            run_background_job(job);
        }
    }
}

fn run_background_job(job: BgFlushJob) {
    let mut guard = BgFlushGuard {
        job: Some(job),
        done: false,
    };
    let outcome = match guard.job.as_ref() {
        Some(j) => match commit_bytes_fenced(&j.path, &j.bytes, &j.writer_lock, &j.ticket) {
            Ok(true) => BgOutcome::Committed,
            Ok(false) => BgOutcome::Superseded,
            Err(e) => {
                warn!(
                    path = %j.path.display(),
                    error = %e,
                    "background object_model.json flush failed"
                );
                BgOutcome::Failed
            }
        },
        None => BgOutcome::Failed,
    };
    guard.finish(outcome);
}

/// Completes a background flush exactly once and clears `bg.in_flight` even if the
/// worker unwinds (panic), then launches the coalesced follow-up when needed.
struct BgFlushGuard {
    job: Option<BgFlushJob>,
    done: bool,
}

impl BgFlushGuard {
    fn finish(&mut self, outcome: BgOutcome) {
        if self.done {
            return;
        }
        self.done = true;
        if let Some(job) = self.job.take() {
            if let Some(next) = complete_background_job(job, outcome) {
                launch_background_job(next);
            }
        }
    }
}

impl Drop for BgFlushGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        if let Some(job) = self.job.take() {
            warn!(
                path = %job.path.display(),
                "background object_model.json flush aborted before completion"
            );
            if let Some(next) = complete_background_job(job, BgOutcome::Failed) {
                launch_background_job(next);
            }
        }
    }
}

fn complete_background_job(job: BgFlushJob, outcome: BgOutcome) -> Option<BgFlushJob> {
    let duration = job.started.elapsed();
    let bytes = match outcome {
        BgOutcome::Failed => 0,
        BgOutcome::Committed | BgOutcome::Superseded => job.bytes.len(),
    };
    let mut g = job.inner.lock().unwrap_or_else(|e| e.into_inner());
    match outcome {
        BgOutcome::Committed => g.tracker.finish_write(job.ticket),
        BgOutcome::Superseded => g.tracker.superseded(job.ticket),
        BgOutcome::Failed => g.tracker.abandon_write(job.ticket),
    }
    g.bg.in_flight = false;
    record_flush_with_metrics(
        &mut g,
        &job.metrics,
        FlushKind::Background,
        job.started_unix_ms,
        duration,
        bytes,
        job.revisions,
        job.coalesced,
    );

    // Group commit: fold all revisions that accumulated while this flush was in
    // flight into a single follow-up write of the latest store.
    let mut follow = None;
    if g.bg.pending {
        g.bg.pending = false;
        if g.tracker.unwritten() > 0 {
            follow = make_background_job(
                &mut g,
                &job.path,
                &job.writer_lock,
                &job.inner,
                &job.metrics,
                true,
            );
            if let Some(ref mut next) = follow {
                next.handle = job.handle.clone();
            }
        }
    }
    drop(g);
    follow
}

/// Thread-safe runtime store for `object_model.json`.
pub struct ModelStore {
    path: PathBuf,
    inner: Arc<Mutex<ModelStoreInner>>,
    writer_lock: Arc<Mutex<StoreFile>>,
    /// `None` uses the process-wide [`crate::metrics::global`] registry; tests may
    /// inject an isolated registry.
    metrics: Option<Arc<Metrics>>,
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
                bg: BgFlushState::default(),
                flush_log: VecDeque::new(),
                next_flush_seq: 0,
                stats: FlushStats::default(),
            })),
            writer_lock,
            metrics: None,
        }
    }

    fn metrics_handle(&self) -> Arc<Metrics> {
        match &self.metrics {
            Some(m) => Arc::clone(m),
            None => crate::metrics::global(),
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
        let metrics = self.metrics_handle();
        metrics.record_mutation(mutation_kind(change));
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
            let started = Instant::now();
            let started_unix_ms = unix_ms_now();
            let revisions = tracker_copy.unwritten();
            let ticket = tracker_copy.begin_write();
            let bytes = match serde_json::to_vec_pretty(booted_copy.store()) {
                Ok(b) => b,
                Err(e) => {
                    tracker_copy.abandon_write(ticket);
                    let duration = started.elapsed();
                    record_flush_with_metrics(
                        &mut g,
                        &metrics,
                        FlushKind::Sync,
                        started_unix_ms,
                        duration,
                        0,
                        revisions,
                        false,
                    );
                    let err = kore_proto::object_model::RpcError::new(
                        kore_proto::object_model::ErrorCode::Internal,
                        format!("serialize object_model.json: {e}"),
                    );
                    on_err(&err);
                    return Err(err);
                }
            };
            let bytes_len = bytes.len();
            let commit = commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket);
            let outcome = finalize_fenced_write(
                &mut g,
                &metrics,
                FlushKind::Sync,
                started,
                started_unix_ms,
                bytes_len,
                revisions,
                false,
                &mut tracker_copy,
                ticket,
                commit,
            );
            match outcome {
                Ok(_) => {
                    g.booted = booted_copy;
                    g.tracker = tracker_copy;
                    on_committed(g.booted.store(), &out);
                    return Ok(out);
                }
                Err(e) => {
                    let err = kore_proto::object_model::RpcError::new(
                        kore_proto::object_model::ErrorCode::Internal,
                        format!("persist object_model.json: {e}"),
                    );
                    on_err(&err);
                    return Err(err);
                }
            }
        }

        g.booted = booted_copy;
        g.tracker = tracker_copy;
        on_committed(g.booted.store(), &out);

        let bg_needed = action == FlushAction::Background
            || (g.bg.in_flight && g.tracker.unwritten() >= REVISION_FLUSH_EVERY);
        if bg_needed {
            if let Some(job) = request_background_flush(
                &mut g,
                &self.path,
                &self.writer_lock,
                &self.inner,
                &metrics,
            ) {
                drop(g);
                launch_background_job(job);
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
        let metrics = self.metrics_handle();
        metrics.record_mutation(mutation_kind(change));
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut booted_copy = g.booted.clone();
        let mut tracker_copy = g.tracker;
        let out = mutate(booted_copy.store_mut())?;
        if let Err(violation) = booted_copy.store().check_invariants() {
            bail!("store invariant violation after mutation: {violation}");
        }
        let _ = tracker_copy.record(change);
        let started = Instant::now();
        let started_unix_ms = unix_ms_now();
        let revisions = tracker_copy.unwritten();
        let ticket = tracker_copy.begin_write();
        let bytes = match serde_json::to_vec_pretty(booted_copy.store()) {
            Ok(b) => b,
            Err(e) => {
                tracker_copy.abandon_write(ticket);
                let duration = started.elapsed();
                record_flush_with_metrics(
                    &mut g,
                    &metrics,
                    FlushKind::Sync,
                    started_unix_ms,
                    duration,
                    0,
                    revisions,
                    false,
                );
                return Err(e.into());
            }
        };
        let bytes_len = bytes.len();
        let commit = commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket);
        finalize_fenced_write(
            &mut g,
            &metrics,
            FlushKind::Sync,
            started,
            started_unix_ms,
            bytes_len,
            revisions,
            false,
            &mut tracker_copy,
            ticket,
            commit,
        )?;
        g.booted = booted_copy;
        g.tracker = tracker_copy;
        Ok(out)
    }

    /// Apply a layout-only revisioned mutation (`StoreChange::Revision`).
    ///
    /// Honors [`FlushTracker`]:
    /// - `FlushAction::None`: keeps in-memory only.
    /// - `FlushAction::Background`: captures JSON under `store_lock` and spawns at
    ///   most one blocking write fenced by `StoreFile::may_rename` so a slower
    ///   background write never overwrites a newer synchronous write. Revisions that
    ///   cross the background threshold while a background write is already in
    ///   flight are coalesced into a single follow-up write once it finishes.
    /// - `FlushAction::Sync`: writes synchronously under `store_lock` with rollback
    ///   (triggered at `REVISION_RESTORE_JUMP - 1` unwritten revisions).
    pub fn mutate_revision<R, F>(&self, mutate: F) -> Result<R>
    where
        F: FnOnce(&mut ObjectModelStore) -> Result<R>,
    {
        let metrics = self.metrics_handle();
        metrics.record_mutation("revision");
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut tracker_preview = g.tracker;
        let action = tracker_preview.record(StoreChange::Revision);
        if action == FlushAction::Sync {
            let mut booted_copy = g.booted.clone();
            let out = mutate(booted_copy.store_mut())?;
            if let Err(violation) = booted_copy.store().check_invariants() {
                bail!("store invariant violation after revision mutation: {violation}");
            }
            let started = Instant::now();
            let started_unix_ms = unix_ms_now();
            let revisions = tracker_preview.unwritten();
            let ticket = tracker_preview.begin_write();
            let bytes = match serde_json::to_vec_pretty(booted_copy.store()) {
                Ok(b) => b,
                Err(e) => {
                    tracker_preview.abandon_write(ticket);
                    let duration = started.elapsed();
                    record_flush_with_metrics(
                        &mut g,
                        &metrics,
                        FlushKind::Sync,
                        started_unix_ms,
                        duration,
                        0,
                        revisions,
                        false,
                    );
                    return Err(e.into());
                }
            };
            let bytes_len = bytes.len();
            let commit = commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket);
            finalize_fenced_write(
                &mut g,
                &metrics,
                FlushKind::Sync,
                started,
                started_unix_ms,
                bytes_len,
                revisions,
                false,
                &mut tracker_preview,
                ticket,
                commit,
            )?;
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

        let bg_needed = action == FlushAction::Background
            || (g.bg.in_flight && g.tracker.unwritten() >= REVISION_FLUSH_EVERY);
        if bg_needed {
            if let Some(job) = request_background_flush(
                &mut g,
                &self.path,
                &self.writer_lock,
                &self.inner,
                &metrics,
            ) {
                drop(g);
                launch_background_job(job);
            }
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
        let metrics = self.metrics_handle();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut tracker_copy = g.tracker;
        let started = Instant::now();
        let started_unix_ms = unix_ms_now();
        let revisions = tracker_copy.unwritten();
        let ticket = tracker_copy.begin_write();
        let bytes = match serde_json::to_vec_pretty(g.booted.store()) {
            Ok(b) => b,
            Err(e) => {
                tracker_copy.abandon_write(ticket);
                let duration = started.elapsed();
                record_flush_with_metrics(
                    &mut g,
                    &metrics,
                    FlushKind::Shutdown,
                    started_unix_ms,
                    duration,
                    0,
                    revisions,
                    false,
                );
                return Err(e.into());
            }
        };
        let bytes_len = bytes.len();
        let commit = commit_bytes_fenced(&self.path, &bytes, &self.writer_lock, &ticket);
        finalize_fenced_write(
            &mut g,
            &metrics,
            FlushKind::Shutdown,
            started,
            started_unix_ms,
            bytes_len,
            revisions,
            false,
            &mut tracker_copy,
            ticket,
            commit,
        )?;
        g.tracker = tracker_copy;
        Ok(())
    }

    /// Snapshot of the bounded in-memory flush log, oldest retained record first.
    pub fn flush_log(&self) -> Vec<FlushRecord> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .flush_log
            .iter()
            .cloned()
            .collect()
    }

    /// Cumulative flush totals plus live background-flush state.
    pub fn flush_stats(&self) -> FlushStats {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut stats = g.stats;
        stats.background_in_flight = g.bg.in_flight;
        stats.background_pending = g.bg.pending;
        stats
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

    fn make_booted_store_with_metrics(dir: &Path) -> (ModelStore, Arc<Metrics>) {
        let mut ms = make_booted_store(dir);
        let metrics = crate::metrics::new();
        ms.metrics = Some(Arc::clone(&metrics));
        (ms, metrics)
    }

    fn session_entity(id: &str, label: &str) -> SessionEntity {
        SessionEntity {
            session_id: SessionId::new(id),
            label: label.into(),
            auto_label: label.into(),
            revision: 1,
            active_window_id: None,
            windows: Vec::new(),
            detached_block_ids: Vec::new(),
        }
    }

    fn counters(metrics: &Metrics) -> serde_json::Value {
        metrics.render_json(&[], &[])["counters"].clone()
    }

    async fn wait_until<F: FnMut() -> bool>(mut cond: F, what: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        assert!(cond(), "timed out waiting for {what}");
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

    #[tokio::test]
    async fn background_flushes_coalesce_into_single_writer() {
        let dir = tmp_dir("coalesce");
        let (ms, metrics) = make_booted_store_with_metrics(&dir);
        ms.mutate_sync(StoreChange::Unrevisioned, |s| {
            s.sessions
                .push(session_entity("session:01900000-0000-7000-8000-000000000010", "coal"));
            Ok(())
        })
        .unwrap();
        assert_eq!(ms.flush_stats().sync_flushes, 1);

        // Deterministic barrier: hold `writer_lock` so the first background flush
        // blocks after writing its temp file and before the rename check.
        let hold = ms.writer_lock.lock().unwrap();

        for _ in 0..REVISION_FLUSH_EVERY {
            ms.mutate_revision(|s| {
                s.sessions[0].revision += 1;
                Ok(())
            })
            .unwrap();
        }
        let stats = ms.flush_stats();
        assert_eq!(stats.background_flushes_started, 1);
        assert!(stats.background_in_flight);
        assert!(!stats.background_pending);

        // Revisions while the first background flush is blocked must NOT spawn a
        // second writer; they are folded into a pending follow-up.
        for _ in 0..64 {
            ms.mutate_revision(|s| {
                s.sessions[0].revision += 1;
                Ok(())
            })
            .unwrap();
        }
        let stats = ms.flush_stats();
        assert_eq!(
            stats.background_flushes_started, 1,
            "at most one background writer may be in flight"
        );
        assert!(stats.background_in_flight);
        assert!(stats.background_pending);
        assert_eq!(stats.background_coalesced_requests, 64);
        assert_eq!(
            ms.flush_log()
                .iter()
                .filter(|r| r.kind == "background")
                .count(),
            0,
            "no background flush has completed while the barrier is held"
        );

        drop(hold);

        wait_until(
            || {
                let s = ms.flush_stats();
                s.background_flushes == 2
                    && !s.background_in_flight
                    && !s.background_pending
                    && ms.unwritten_revisions() == 0
            },
            "coalesced follow-up background flush",
        )
        .await;

        let stats = ms.flush_stats();
        assert_eq!(stats.background_flushes_started, 2);
        assert_eq!(stats.background_coalesced_requests, 64);

        let log = ms.flush_log();
        let bg: Vec<&FlushRecord> = log.iter().filter(|r| r.kind == "background").collect();
        assert_eq!(bg.len(), 2, "initial background flush + one coalesced follow-up");
        assert_eq!(bg[0].revisions, REVISION_FLUSH_EVERY);
        assert!(!bg[0].coalesced);
        assert_eq!(bg[1].revisions, 64, "follow-up captures later revisions in one write");
        assert!(bg[1].coalesced);
        assert_eq!(bg[0].seq + 1, bg[1].seq);
        assert!(bg[1].bytes > 0);

        let on_disk = load_existing_store(ms.path()).unwrap().unwrap();
        assert_eq!(on_disk.sessions[0].revision, 1 + REVISION_FLUSH_EVERY + 64);

        // Metrics reflect assignments across all mutation kinds and flush counters.
        let c = counters(&metrics);
        assert_eq!(c["kore_modelstore_mutations_total"]["kind"]["revision"], 576);
        assert_eq!(c["kore_modelstore_mutations_total"]["kind"]["grouped"], 64);
        assert_eq!(c["kore_modelstore_flushes_total"]["kind"]["sync"], 1);
        assert_eq!(c["kore_modelstore_flushes_total"]["kind"]["background"], 2);
        assert_eq!(c["kore_modelstore_flushes_total"]["kind"]["shutdown"], 0);
        assert_eq!(c["kore_modelstore_flush_revisions_total"], 576);
        assert_eq!(c["kore_modelstore_flush_coalesced_total"], 1);
        let bytes_sum: u64 = log.iter().map(|r| r.bytes as u64).sum();
        assert!(bytes_sum > 0);
        assert_eq!(c["kore_modelstore_flush_bytes_total"], bytes_sum);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flush_log_ring_is_bounded_and_records_fields() {
        let dir = tmp_dir("ring");
        let ms = make_booted_store(&dir);
        let total = FLUSH_LOG_CAPACITY + 10;
        {
            let mut g = ms.inner.lock().unwrap();
            for i in 0..total {
                g.push_flush_record(
                    FlushKind::Sync,
                    1_700_000_000_000 + i as u64,
                    Duration::from_micros(12 + i as u64),
                    100 + i,
                    i as u64,
                    i % 2 == 0,
                );
            }
        }
        let log = ms.flush_log();
        assert_eq!(log.len(), FLUSH_LOG_CAPACITY);
        let i = (total - FLUSH_LOG_CAPACITY) as u64;
        assert_eq!(log[0].seq, i + 1);
        assert_eq!(log.last().unwrap().seq, total as u64);
        let first = &log[0];
        assert_eq!(first.kind, "sync");
        assert_eq!(first.started_unix_ms, 1_700_000_000_000 + i);
        assert_eq!(first.duration_us, 12 + i);
        assert_eq!(first.bytes, 100 + i as usize);
        assert_eq!(first.revisions, i);
        assert!(first.coalesced);

        let value = serde_json::to_value(first).unwrap();
        for key in [
            "seq",
            "kind",
            "started_unix_ms",
            "duration_us",
            "bytes",
            "revisions",
            "coalesced",
        ] {
            assert!(value.get(key).is_some(), "missing FlushRecord key {key}");
        }

        let stats = ms.flush_stats();
        assert_eq!(stats.flush_count, total as u64);
        assert_eq!(stats.sync_flushes, total as u64);
        assert_eq!(
            stats.bytes_written,
            (0..total).map(|i| (100 + i) as u64).sum::<u64>()
        );
        assert_eq!(
            stats.revisions_written,
            (0..total).map(|i| i as u64).sum::<u64>()
        );
        assert_eq!(
            stats.coalesced_flushes,
            (0..total).filter(|i| i % 2 == 0).count() as u64
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flush_stats_totals_by_kind() {
        let dir = tmp_dir("stats");
        let ms = make_booted_store(&dir);
        ms.mutate_sync(StoreChange::Unrevisioned, |s| {
            s.sessions
                .push(session_entity("session:01900000-0000-7000-8000-000000000011", "stats"));
            Ok(())
        })
        .unwrap();
        let sync_bytes = ms.flush_log()[0].bytes;
        {
            let mut g = ms.inner.lock().unwrap();
            g.push_flush_record(
                FlushKind::Background,
                1_000,
                Duration::from_micros(50),
                200,
                5,
                true,
            );
            g.push_flush_record(
                FlushKind::Shutdown,
                2_000,
                Duration::from_micros(70),
                300,
                0,
                false,
            );
        }
        let stats = ms.flush_stats();
        assert_eq!(stats.flush_count, 3);
        assert_eq!(stats.sync_flushes, 1);
        assert_eq!(stats.background_flushes, 1);
        assert_eq!(stats.shutdown_flushes, 1);
        assert_eq!(stats.bytes_written, sync_bytes as u64 + 200 + 300);
        assert_eq!(stats.revisions_written, 5);
        assert_eq!(stats.coalesced_flushes, 1);
        assert!(!stats.background_in_flight);
        assert!(!stats.background_pending);

        let value = serde_json::to_value(stats).unwrap();
        for key in [
            "flush_count",
            "sync_flushes",
            "background_flushes",
            "shutdown_flushes",
            "bytes_written",
            "revisions_written",
            "coalesced_flushes",
        ] {
            assert!(value.get(key).is_some(), "missing FlushStats key {key}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_and_shutdown_flushes_feed_metrics_and_mutation_kinds() {
        let dir = tmp_dir("metrics-sync");
        let (ms, metrics) = make_booted_store_with_metrics(&dir);
        ms.mutate_sync(StoreChange::Unrevisioned, |s| {
            s.sessions
                .push(session_entity("session:01900000-0000-7000-8000-000000000012", "m"));
            Ok(())
        })
        .unwrap();
        ms.mutate_and_commit(
            StoreChange::SyncRevision,
            |s| {
                s.sessions[0].revision += 1;
                Ok(())
            },
            |_, _| {},
            |_| {},
        )
        .unwrap();
        ms.flush_sync().unwrap();

        let log = ms.flush_log();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0].kind, "sync");
        assert_eq!(log[0].revisions, 0);
        assert_eq!(log[1].kind, "sync");
        assert_eq!(log[1].revisions, 1);
        assert_eq!(log[2].kind, "shutdown");
        assert_eq!(log[2].revisions, 0);
        for record in &log {
            assert!(record.started_unix_ms > 0);
            assert!(record.bytes > 0);
            assert!(!record.coalesced);
        }

        let stats = ms.flush_stats();
        assert_eq!(stats.flush_count, 3);
        assert_eq!(stats.sync_flushes, 2);
        assert_eq!(stats.shutdown_flushes, 1);
        assert_eq!(stats.background_flushes, 0);
        assert_eq!(
            stats.bytes_written,
            log.iter().map(|r| r.bytes as u64).sum::<u64>()
        );
        assert_eq!(stats.revisions_written, 1);
        assert_eq!(stats.coalesced_flushes, 0);

        let c = counters(&metrics);
        assert_eq!(
            c["kore_modelstore_mutations_total"]["kind"]["unrevisioned"],
            1
        );
        assert_eq!(
            c["kore_modelstore_mutations_total"]["kind"]["sync_revision"],
            1
        );
        assert_eq!(c["kore_modelstore_flushes_total"]["kind"]["sync"], 2);
        assert_eq!(c["kore_modelstore_flushes_total"]["kind"]["shutdown"], 1);
        assert_eq!(c["kore_modelstore_flushes_total"]["kind"]["background"], 0);
        assert_eq!(c["kore_modelstore_flush_revisions_total"], 1);
        assert_eq!(c["kore_modelstore_flush_coalesced_total"], 0);
        assert_eq!(c["kore_modelstore_flush_bytes_total"], stats.bytes_written);
        let _ = fs::remove_dir_all(&dir);
    }
}
