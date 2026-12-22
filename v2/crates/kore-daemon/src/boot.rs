//! Sealed v2.1 daemon boot sequence (`PROTOCOL_V2.md` §"Daemon boot and session membership").
//!
//! Enforces the exact type-checked order:
//! 1. Load/init persistent `NodeIdentity` (`host_id` + `node_id` + legacy alias).
//! 2. If `object_model.json` exists, load and validate `check_invariants()` BEFORE
//!    touching any shim (a corrupt store fails boot cleanly without side effects).
//! 3. `PtyManager::boot` (`recover_on_startup` re-attaches live shims & hydrates checkpoints).
//! 4. If `object_model.json` was absent, run `migrate_from_v2_0` (re-keying any 8-hex
//!    collision losers BEFORE boot reconciliation).
//! 5. Build `mut local = pty.local_pty_inventory()` and run `store.reconcile_boot(&local)`.
//! 6. Execute `plan.reap()`, `plan.delete_checkpoints()`, and log every `plan.foreign()`.
//! 7. Verify `unapplied.store().check_invariants()` before writing.
//! 8. `let booted: BootedStore = unapplied.applied(&mut local)`.
//! 9. `booted.persist_restored(...)` — jump revisions (`+1024`) and write `object_model.json`.
//! 10. If migrated from `layout_tree.json`, rename it to `layout_tree.json.v2_0`
//!     (leaving `layouts.json` untouched for rollback).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use kore_proto::object_model::{
    BootReconciliation, BootedStore, FlushTracker, LegacyBlock, NodeId, StoreFile,
};
use kore_pty::PtyManager;
use tracing::{info, warn};

use crate::identity::NodeIdentity;
use crate::migrate::{backup_legacy_layout_tree, migrate_from_v2_0};
use crate::model_store::{load_existing_store, object_model_path, write_boot_store, ModelStore};

pub struct BootReport {
    pub identity: NodeIdentity,
    pub pty: Arc<PtyManager>,
    pub model_store: Arc<ModelStore>,
    pub plan: BootReconciliation,
    pub migrated: bool,
}

/// Run the full sealed v2.1 boot sequence for a daemon on `runtime_dir`.
///
/// Callers MUST already hold the exclusive `<runtime_dir>/daemon.lock` guard.
pub async fn boot_v2_1(
    runtime_dir: &Path,
    host_config_dir: Option<&Path>,
    legacy_host_name: String,
    peer_nodes: &BTreeMap<String, NodeId>,
    peers_pending: bool,
    extra_remote_blocks: &[LegacyBlock],
) -> Result<BootReport> {
    // 1. Identity (`host_id` in config dir, `node_id` in runtime dir).
    let identity = NodeIdentity::load_or_init(runtime_dir, host_config_dir, legacy_host_name)
        .context("initialize node identity")?;

    // 2. Load & validate existing `object_model.json` BEFORE touching any shim.
    let om_path = object_model_path(runtime_dir);
    let existing_store = load_existing_store(&om_path)?;

    // 3. Recover live immortal shims and dormant VT checkpoints.
    let pty = PtyManager::boot(identity.node_id.0.clone(), runtime_dir.to_path_buf())
        .await
        .context("boot PtyManager")?;

    // 4. First v2.1 boot: migrate from v2.0 `layout_tree.json` (if present) or empty tree.
    let (store, layout_backup_path, migrated) = match existing_store {
        Some(store) => (store, None, false),
        None => {
            let m = migrate_from_v2_0(
                runtime_dir,
                &identity,
                &pty,
                peer_nodes,
                peers_pending,
                extra_remote_blocks,
            )
            .await?;
            (m.migration.store, m.layout_tree_path, true)
        }
    };

    // 5. Boot steps 3 & 4: reconcile store against live/checkpoint local inventory.
    let mut local = pty.local_pty_inventory();
    let unapplied = store.reconcile_boot(&local);
    let plan = unapplied.plan().clone();

    // 6. Carry out plan reaps and checkpoint deletions; log foreign PTYs untouched.
    for id in plan.reap() {
        info!(block_id = %id, "boot step 4: reaping orphaned local PTY shim");
        if let Err(e) = pty.reap_block(id.as_str()).await {
            warn!(block_id = %id, error = %e, "failed to reap orphaned local PTY shim");
        }
    }
    for id in plan.delete_checkpoints() {
        info!(block_id = %id, "boot step 4: deleting orphaned local VT checkpoint");
        pty.delete_checkpoint(id.as_str());
    }
    for (id, home) in plan.foreign() {
        warn!(
            block_id = %id,
            home_node_id = %home.0,
            "boot step 4: preserving foreign PTY/checkpoint whose home daemon is absent; run `kore daemon reap --home {}` if retired",
            home.0
        );
    }

    // 7. Re-verify invariants after reconciliation before writing anything.
    if let Err(violation) = unapplied.store().check_invariants() {
        bail!("post-reconcile object_model invariant violation (aborting without write): {violation}");
    }

    // 8. Seal the boot plan -> `BootedStore` (compile-time proof step 4 preceded any home list).
    let booted: BootedStore = unapplied.applied(&mut local);

    // 9. Boot step 6: jump every session revision by `REVISION_RESTORE_JUMP` and write atomically.
    let writer_lock = Arc::new(Mutex::new(StoreFile::default()));
    let mut tracker = FlushTracker::default();
    let booted = booted
        .persist_restored(|s| write_boot_store(&om_path, s, &writer_lock, &mut tracker))
        .context("persist restored object_model.json")?;

    // 10. Backup legacy `layout_tree.json` -> `layout_tree.json.v2_0` only AFTER durable write.
    if let Some(ref old_path) = layout_backup_path {
        backup_legacy_layout_tree(old_path)?;
    }

    let foreign = plan.foreign().to_vec();
    let model_store = Arc::new(ModelStore::from_booted(
        om_path,
        booted,
        local,
        foreign,
        writer_lock,
        tracker,
    ));

    // Sync persisted `options.ephemeral` flags from `object_model.json` onto
    // recovered local PTYs (handles pre-fix shims whose ShimStoredMeta lacked `ephemeral`).
    {
        let snap = model_store.snapshot();
        for blk in &snap.blocks {
            if blk
                .options
                .as_ref()
                .and_then(|o| o.get("ephemeral"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                let _ = pty.set_ephemeral(blk.block_id.as_str(), true);
            }
        }
    }

    info!(
        host_id = %identity.host_id.0,
        node_id = %identity.node_id.0,
        migrated,
        reaped = plan.reap().len(),
        deleted_checkpoints = plan.delete_checkpoints().len(),
        foreign = plan.foreign().len(),
        "sealed v2.1 boot completed"
    );

    Ok(BootReport {
        identity,
        pty,
        model_store,
        plan,
        migrated,
    })
}

/// Offline foreign-home reap helper (exposed to `kore daemon reap --home` when
/// no daemon is currently running on `runtime_dir`).
///
/// Rejects invalid UUIDs, refuses this daemon's own persisted `node_id`, and
/// skips any block still referenced in `object_model.json`.
pub async fn reap_foreign_home_offline(
    runtime_dir: &Path,
    home: &NodeId,
) -> Result<(usize, usize)> {
    let raw = home.0.trim();
    let target = uuid::Uuid::parse_str(raw)
        .map_err(|_| anyhow::anyhow!("bad_request: invalid home_node_id UUID: {raw:?}"))?
        .hyphenated()
        .to_string();
    kore_proto::fs_sec::ensure_private_dir(runtime_dir)?;
    let lock_path = runtime_dir.join("daemon.lock");
    let _lock = kore_proto::fs_sec::acquire_exclusive_lock(&lock_path)
        .with_context(|| format!("acquire daemon lock {}", lock_path.display()))?;
    let node_id_path = runtime_dir.join("node_id");
    if node_id_path.exists() {
        if let Ok(own) = std::fs::read_to_string(&node_id_path) {
            if own.trim().eq_ignore_ascii_case(&target) {
                bail!("bad_request: refusing to reap this daemon's own node_id ({target})");
            }
        }
    }
    let mut protected = BTreeSet::new();
    let om_path = object_model_path(runtime_dir);
    if let Ok(Some(store)) = load_existing_store(&om_path) {
        for b in store.blocks {
            protected.insert(b.block_id.0);
        }
    }
    let canonical = NodeId::from(target.as_str());
    PtyManager::reap_foreign_home_offline(runtime_dir, &canonical, &protected).await
}
