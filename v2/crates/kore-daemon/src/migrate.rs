//! One-time v2.0 `layout_tree.json` → v2.1 `object_model.json` migration.
//!
//! Follows `PROTOCOL_V2.md` §"Migration from the v2.0 layout tree":
//! - Reads `<runtime_dir>/layout_tree.json` if present (fails boot if malformed).
//! - Builds `LegacyBlock` list from live/dormant local PTYs (plus any known remote blocks).
//! - Runs `kore_proto::object_model::migrate_layout_tree`.
//! - Re-keys any local blocks in `Migration::renamed` (8-hex collision losers) in
//!   `PtyManager` BEFORE boot reconciliation so they are never reaped.
//! - After `object_model.json` is written, renames `layout_tree.json` →
//!   `layout_tree.json.v2_0` (leaving `layouts.json` untouched for rollback).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use kore_proto::object_model::{
    migrate_layout_tree, BlockId, LegacyBlock, Migration, MigrationInput, NodeId,
};
use kore_pty::PtyManager;
use tracing::{info, warn};

use crate::identity::{mint_uuid_v7, NodeIdentity};

pub const LEGACY_LAYOUT_TREE_FILE: &str = "layout_tree.json";
pub const LEGACY_LAYOUT_TREE_BACKUP: &str = "layout_tree.json.v2_0";

/// Authoritative v2.0 layout tree path (`<runtime_dir>/state/layout_tree.json`,
/// matching `WorkbenchStore::layout_tree_path()`).
pub fn legacy_layout_tree_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("state").join(LEGACY_LAYOUT_TREE_FILE)
}

pub struct MigratedStore {
    pub migration: Migration,
    pub layout_tree_path: Option<PathBuf>,
}

/// Run v2.0 → v2.1 migration from `<runtime_dir>/state/layout_tree.json` (if present)
/// and local PTY inventory. Re-keys collided local blocks BEFORE returning so
/// boot reconciliation (`reconcile_boot`) matches them cleanly.
pub async fn migrate_from_v2_0(
    runtime_dir: &Path,
    identity: &NodeIdentity,
    pty: &Arc<PtyManager>,
    peer_nodes: &BTreeMap<String, NodeId>,
    peers_pending: bool,
    extra_remote_blocks: &[LegacyBlock],
) -> Result<MigratedStore> {
    let layout_path = legacy_layout_tree_path(runtime_dir);
    let (old_tree, has_layout_file) = if layout_path.exists() {
        let raw = fs::read_to_string(&layout_path)
            .with_context(|| format!("read legacy layout tree {}", layout_path.display()))?;
        let val: serde_json::Value = serde_json::from_str(&raw)
            .with_context(|| format!("parse legacy layout tree {}", layout_path.display()))?;
        (Some(val), true)
    } else {
        (None, false)
    };

    // Include every local block (running + dormant, including ephemeral ones per Migration step 4).
    let mut legacy_blocks: Vec<LegacyBlock> = pty
        .list_blocks()
        .into_iter()
        .map(|b| LegacyBlock {
            block_id: BlockId::new(&b.id),
            label: if !b.custom_title.is_empty() {
                b.custom_title
            } else if !b.name.is_empty() {
                b.name
            } else {
                b.id.clone()
            },
            host_id: identity.host_id.clone(),
            node_id: identity.node_id.clone(),
            created_at_ms: b.created_at.saturating_mul(1000),
        })
        .collect();
    legacy_blocks.extend(extra_remote_blocks.iter().cloned());

    let mut mint = mint_uuid_v7;
    let migration = migrate_layout_tree(
        old_tree.as_ref(),
        MigrationInput {
            host_id: &identity.host_id,
            node_id: &identity.node_id,
            blocks: &legacy_blocks,
            peer_nodes,
            peers_pending,
            session_label: "default",
        },
        &mut mint,
    )
    .context("migrate v2.0 layout_tree.json to v2.1 object_model")?;

    for id in &migration.collisions {
        warn!(block_id = %id, "v2.0 migration detected 8-hex block ID collision across nodes");
    }
    for id in &migration.unresolved {
        warn!(block_id = %id, "v2.0 migration kept unresolved remote leaf (peer offline/pending)");
    }
    for (old_id, new_id) in &migration.renamed {
        warn!(
            old_block_id = %old_id,
            new_block_id = %new_id,
            "v2.0 migration re-keying local block that lost 8-hex collision to remote leaf (running shell keeps old KORE_BLOCK)"
        );
        pty.rekey_block_id(old_id.as_str(), new_id.as_str())
            .await
            .with_context(|| format!("re-key collided local block {old_id} -> {new_id}"))?;
    }

    info!(
        had_layout_tree = has_layout_file,
        sessions = migration.store.sessions.len(),
        blocks = migration.store.blocks.len(),
        unresolved = migration.unresolved.len(),
        collisions = migration.collisions.len(),
        renamed = migration.renamed.len(),
        "completed v2.0 -> v2.1 object model migration"
    );

    Ok(MigratedStore {
        migration,
        layout_tree_path: has_layout_file.then_some(layout_path),
    })
}

/// Return the newest existing `layout_tree.json.v2_0*` backup path alongside
/// `layout_tree_path` (preferring the highest `.v2_0.<n>`, then `.v2_0`).
pub fn latest_legacy_layout_backup(layout_tree_path: &Path) -> Option<PathBuf> {
    let parent = layout_tree_path.parent()?;
    let prefix = format!("{LEGACY_LAYOUT_TREE_BACKUP}.");
    let mut best_num: Option<(u64, PathBuf)> = None;
    if let Ok(rd) = fs::read_dir(parent) {
        for ent in rd.flatten() {
            let fname = ent.file_name();
            let Some(name) = fname.to_str() else {
                continue;
            };
            if let Some(rest) = name.strip_prefix(&prefix) {
                if let Ok(n) = rest.parse::<u64>() {
                    if best_num.as_ref().is_none_or(|(cur, _)| n > *cur) {
                        best_num = Some((n, ent.path()));
                    }
                }
            }
        }
    }
    if let Some((_, p)) = best_num {
        return Some(p);
    }
    let base = layout_tree_path.with_file_name(LEGACY_LAYOUT_TREE_BACKUP);
    base.exists().then_some(base)
}

/// Rename `<runtime_dir>/state/layout_tree.json` → `layout_tree.json.v2_0`
/// after `object_model.json` has been durably written (leaving `layouts.json`
/// untouched). Never overwrites an existing `.v2_0` rollback copy — subsequent
/// migrations append strictly monotonically to `.v2_0.<max+1>` so numbering
/// stays time-ordered even when earlier backups are deleted (L7).
pub fn backup_legacy_layout_tree(layout_tree_path: &Path) -> Result<()> {
    if !layout_tree_path.exists() {
        return Ok(());
    }
    let mut backup_path = layout_tree_path.with_file_name(LEGACY_LAYOUT_TREE_BACKUP);
    if backup_path.exists() {
        let prefix = format!("{LEGACY_LAYOUT_TREE_BACKUP}.");
        let mut max_n = 0u64;
        if let Some(parent) = layout_tree_path.parent() {
            if let Ok(rd) = fs::read_dir(parent) {
                for ent in rd.flatten() {
                    let fname = ent.file_name();
                    if let Some(rest) = fname.to_str().and_then(|s| s.strip_prefix(&prefix)) {
                        if let Ok(n) = rest.parse::<u64>() {
                            max_n = max_n.max(n);
                        }
                    }
                }
            }
        }
        backup_path = layout_tree_path.with_file_name(format!(
            "{LEGACY_LAYOUT_TREE_BACKUP}.{}",
            max_n.saturating_add(1)
        ));
    }
    fs::rename(layout_tree_path, &backup_path).with_context(|| {
        format!(
            "rename {} -> {}",
            layout_tree_path.display(),
            backup_path.display()
        )
    })?;
    Ok(())
}
