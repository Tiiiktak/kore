//! Real-PTY E2E tests for v2.1 Milestone M1:
//! - Host & node identity persistence (`host_id` shared across config dir, `node_id` unique UUIDv7)
//! - Caller-minted `block:<uuidv7>`, `home_node_id` in shim/checkpoint, `KORE_BLOCK`/`KORE_SESSION`/`KORE_HOST` env
//! - Sealed boot order (`check_invariants` before touching shims, `reconcile_boot` -> reap/delete -> `applied` -> `persist_restored`)
//! - Crash-restart `+1024` revision jump
//! - v2.0 -> v2.1 migration (8-hex collision re-keying, remote leaf preservation, v2.0 zoom focus preservation, `layout_tree.json.v2_0` backup)
//! - Orphan reap, foreign preservation, `rewrite_home_node_id`, and `reap_foreign_home` (live + offline)

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use kore_daemon::boot::{boot_v2_1, reap_foreign_home_offline};
use kore_daemon::identity::{mint_uuid_v7, NodeIdentity};
use kore_daemon::migrate::{LEGACY_LAYOUT_TREE_BACKUP, LEGACY_LAYOUT_TREE_FILE};
use kore_daemon::model_store::{load_existing_store, object_model_path};
use kore_proto::fs_sec::{ensure_private_dir, write_private_file_new};
use kore_proto::model::PaneSize;
use kore_proto::object_model::{
    BlockEntity, BlockId, HostId, LayerEntity, LayerId, LayerKind, LegacyBlock, NodeId,
    ObjectModelStore, SessionEntity, SessionId, StoreChange, TreeNode, WindowEntity, WindowId,
    FULL_RECT, REVISION_RESTORE_JUMP, STORE_SCHEMA_VERSION, TERMINAL_CREATOR,
    TERMINAL_SHELL_FLAVOR,
};
use kore_pty::{CreateBlockOpts, PtyManager};
use serde_json::json;
use uuid::Uuid;

fn tmp_root(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "kore-v21-m1-{tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    ensure_private_dir(&p).unwrap();
    p
}

#[tokio::test]
async fn e2e_m1_cold_boot_identity_env_and_restart_revision_jump() {
    let root = tmp_root("cold");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let shared_cfg = root.join("shared-cfg");
    let rt1 = root.join("rt1");
    let rt2 = root.join("rt2");

    // 1. Cold boot creates persistent host_id, UUIDv7 node_id, and object_model.json.
    let boot1 = boot_v2_1(
        &rt1,
        Some(&shared_cfg),
        "legacy-box-1".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await
    .unwrap();
    guard.track(boot1.pty.clone());
    assert!(boot1.migrated);
    assert!(object_model_path(&rt1).exists());
    let snap1 = boot1.model_store.snapshot();
    assert_eq!(snap1.schema, STORE_SCHEMA_VERSION);
    assert_eq!(snap1.host_id, boot1.identity.host_id);
    assert_eq!(snap1.node_id, boot1.identity.node_id);
    assert_eq!(snap1.sessions.len(), 1);
    let session_id = snap1.sessions[0].session_id.clone();

    // 2. Second daemon sharing the same config dir inherits host_id but gets a distinct node_id.
    let id2 = NodeIdentity::load_or_init(&rt2, Some(&shared_cfg), "legacy-box-2".into()).unwrap();
    assert_eq!(id2.host_id, boot1.identity.host_id);
    assert_ne!(id2.node_id, boot1.identity.node_id);

    // 3. Spawn a live block with caller-minted UUIDv7 block_id + home_node_id + KORE_SESSION/KORE_HOST.
    boot1.pty.set_server_env(
        format!("unix://{}/daemon.sock", rt1.display()),
        boot1.identity.node_id.0.clone(),
    );
    let minted_block = BlockId::from_uuid(mint_uuid_v7());
    let blk = boot1
        .pty
        .create_block(CreateBlockOpts {
            block_id: Some(minted_block.as_str().to_string()),
            home_node_id: Some(boot1.identity.node_id.0.clone()),
            name: Some("shell-1".into()),
            session_id: Some(session_id.as_str().to_string()),
            cwd: Some("/tmp".into()),
            command: Some(vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf 'M1B=%s\\nM1S=%s\\nM1H=%s\\nM1U=%s\\nM1DONE\\n' \"$KORE_BLOCK\" \"$KORE_SESSION\" \"$KORE_HOST\" \"$KORE_SERVER\"; sleep 30".into(),
            ]),
            size: Some(PaneSize::clamped(100, 30, 800, 480)),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(blk.id, minted_block.as_str());

    // Duplicate caller-minted block_id MUST be rejected.
    assert!(boot1
        .pty
        .create_block(CreateBlockOpts {
            block_id: Some(minted_block.as_str().to_string()),
            command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 1".into()]),
            ..Default::default()
        })
        .await
        .is_err());

    // Malformed block_id MUST be rejected.
    assert!(boot1
        .pty
        .create_block(CreateBlockOpts {
            block_id: Some("not-a-block-id".into()),
            command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 1".into()]),
            ..Default::default()
        })
        .await
        .is_err());

    // Verify shell received exact KORE_BLOCK, KORE_SESSION, KORE_HOST, KORE_SERVER.
    let exp_b = format!("M1B={}", minted_block.as_str());
    let exp_s = format!("M1S={}", session_id.as_str());
    let exp_h = format!("M1H={}", boot1.identity.node_id.0);
    let exp_u = format!("M1U=unix://{}/daemon.sock", rt1.display());
    let mut saw_env = false;
    for _ in 0..50 {
        let cap = boot1.pty.capture(&blk.id, 40, false, false).unwrap_or_default();
        if cap.contains("M1DONE")
            && cap.contains(&exp_b)
            && cap.contains(&exp_s)
            && cap.contains(&exp_h)
            && cap.contains(&exp_u)
        {
            saw_env = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    assert!(saw_env, "expected M1 env lines in PTY capture");

    // Persist the block in object_model.json synchronously.
    let rev_before_restart = boot1
        .model_store
        .mutate_sync(StoreChange::SyncRevision, |s| {
            let win_id = WindowId::from_uuid(mint_uuid_v7());
            let layer_id = LayerId::from_uuid(mint_uuid_v7());
            s.blocks.push(BlockEntity {
                block_id: minted_block.clone(),
                session_id: session_id.clone(),
                label: "shell-1".into(),
                creator_name: TERMINAL_CREATOR.into(),
                flavor: TERMINAL_SHELL_FLAVOR.into(),
                host_id: boot1.identity.host_id.clone(),
                node_id: Some(boot1.identity.node_id.clone()),
                legacy_node_ip: None,
                options: None,
                created_at_ms: 1000,
                last_exit: None,
            });
            s.sessions[0].windows.push(WindowEntity {
                window_id: win_id.clone(),
                label: "W1".into(),
                layers: vec![LayerEntity {
                    layer_id,
                    kind: LayerKind::Tiled,
                    bounds: FULL_RECT,
                    state: None,
                    root: Some(TreeNode::Block {
                        block_id: minted_block.clone(),
                    }),
                    last_focused_block_id: Some(minted_block.clone()),
                }],
                focused_block_id: Some(minted_block.clone()),
                zoomed_block_id: None,
                tiled_zoomed_block_id: None,
                layer_focus_order: Vec::new(),
            });
            s.sessions[0].active_window_id = Some(win_id);
            s.sessions[0].revision += 1;
            Ok(s.sessions[0].revision)
        })
        .unwrap();

    // 4. Simulate restart: drop boot1 (live shim stays alive!), boot again on rt1.
    boot1.pty.flush_checkpoints();
    let host_before = boot1.identity.host_id.clone();
    let node_before = boot1.identity.node_id.clone();
    drop(boot1);

    let boot2 = boot_v2_1(
        &rt1,
        Some(&shared_cfg),
        "legacy-box-1".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await
    .unwrap();
    guard.track(boot2.pty.clone());
    assert!(!boot2.migrated);
    assert_eq!(boot2.identity.host_id, host_before);
    assert_eq!(boot2.identity.node_id, node_before);
    assert!(boot2.plan.reap().is_empty());
    assert!(boot2.pty.get_block(minted_block.as_str()).is_some());

    // Session revision must have jumped by REVISION_RESTORE_JUMP and been written to disk!
    let on_disk = load_existing_store(&object_model_path(&rt1)).unwrap().unwrap();
    assert_eq!(
        on_disk.sessions[0].revision,
        rev_before_restart + REVISION_RESTORE_JUMP
    );
    let _ = boot2.pty.reap_block(minted_block.as_str()).await;
}

#[tokio::test]
async fn e2e_m1_corrupt_store_aborts_before_touching_live_shims() {
    let root = tmp_root("corrupt");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg_dir = root.join("cfg");
    let rt = root.join("rt");

    // Spawn a real live shim first.
    let pty1 = PtyManager::boot("pre".into(), rt.clone()).await.unwrap();
    guard.track(pty1.clone());
    let blk = pty1
        .create_block(CreateBlockOpts {
            command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
            ..Default::default()
        })
        .await
        .unwrap();
    drop(pty1);

    // Write an object_model.json that violates invariant 2 (window with 0 layers).
    let bad = ObjectModelStore {
        schema: STORE_SCHEMA_VERSION,
        host_id: HostId::from("00000000-0000-4000-8000-000000000001"),
        node_id: NodeId::from("01900000-0000-7000-8000-000000000001"),
        sessions: vec![SessionEntity {
            session_id: SessionId::new("session:01900000-0000-7000-8000-000000000001"),
            label: "bad".into(),
            auto_label: "bad".into(),
            revision: 1,
            active_window_id: Some(WindowId::new("window:01900000-0000-7000-8000-000000000001")),
            windows: vec![WindowEntity {
                window_id: WindowId::new("window:01900000-0000-7000-8000-000000000001"),
                label: "W".into(),
                layers: Vec::new(), // invariant violation!
                focused_block_id: None,
                zoomed_block_id: None,
                tiled_zoomed_block_id: None,
                layer_focus_order: Vec::new(),
            }],
            detached_block_ids: Vec::new(),
        }],
        blocks: Vec::new(),
    };
    let om_path = object_model_path(&rt);
    let raw_bad = serde_json::to_vec_pretty(&bad).unwrap();
    write_private_file_new(&om_path, &raw_bad).unwrap();

    // Boot MUST fail and leave BOTH object_model.json and the live shim untouched!
    let res = boot_v2_1(
        &rt,
        Some(&cfg_dir),
        "box".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await;
    assert!(res.is_err(), "corrupt store must fail boot");
    assert_eq!(fs::read(&om_path).unwrap(), raw_bad);

    let pty_check = PtyManager::boot("check".into(), rt.clone()).await.unwrap();
    guard.track(pty_check.clone());
    assert!(
        pty_check.get_block(&blk.id).is_some(),
        "live shim must NOT be touched when boot step 1 fails invariants"
    );
    let _ = pty_check.reap_block(&blk.id).await;
}

#[tokio::test]
async fn e2e_m1_v2_0_migration_rekeys_collision_preserves_zoom_remote_and_backups() {
    let root = tmp_root("migrate");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg_dir = root.join("cfg");
    let rt = root.join("rt");

    // Pre-populate v2.0 live shims with 8-hex IDs + legacy layouts.json + layout_tree.json.
    let pty_pre = PtyManager::boot("v20-host".into(), rt.clone()).await.unwrap();
    guard.track(pty_pre.clone());
    for bid in ["block:aaaa1111", "block:bbbb2222", "block:cccc3333"] {
        pty_pre
            .create_block(CreateBlockOpts {
                block_id: Some(bid.into()),
                name: Some(format!("kore-{}", &bid[6..])),
                command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    pty_pre.flush_checkpoints();
    drop(pty_pre);

    // Legacy layouts.json must remain untouched for rollback.
    let layouts_path = rt.join("layouts.json");
    fs::write(&layouts_path, br#"{"profiles":{"default":{}}}"#).unwrap();

    // Legacy layout_tree.json:
    // - block:aaaa1111 is marked remote on 198.51.100.2 (collides with local block:aaaa1111!)
    // - block:bbbb2222 is local AND zoomed while focused_block points at aaaa1111
    // - block:dddd4444 is an offline remote leaf on 198.51.100.9
    let old_tree = json!({
        "revision": 42,
        "focused_block": "block:aaaa1111",
        "zoomed_block": "block:bbbb2222",
        "remote_blocks": {
            "block:aaaa1111": "198.51.100.2",
            "block:dddd4444": "198.51.100.9"
        },
        "root": {
            "type": "split",
            "id": "sp-1",
            "dir": "row",
            "ratio": 0.5,
            "a": { "type": "leaf", "block_id": "block:aaaa1111" },
            "b": {
                "type": "split",
                "id": "sp-2",
                "dir": "col",
                "ratio": 0.6,
                "a": { "type": "leaf", "block_id": "block:bbbb2222" },
                "b": { "type": "leaf", "block_id": "block:dddd4444" }
            }
        }
    });
    fs::write(
        rt.join(LEGACY_LAYOUT_TREE_FILE),
        serde_json::to_vec_pretty(&old_tree).unwrap(),
    )
    .unwrap();

    let peer2_node = NodeId::from("01900000-0000-7000-8000-000000000002");
    let mut peer_nodes = BTreeMap::new();
    peer_nodes.insert("198.51.100.2".to_string(), peer2_node.clone());
    let extra_remote = vec![LegacyBlock {
        block_id: BlockId::new("block:aaaa1111"),
        label: "remote-a".into(),
        host_id: HostId::from("00000000-0000-4000-8000-000000000099"),
        node_id: peer2_node.clone(),
        created_at_ms: 500,
    }];

    let boot = boot_v2_1(
        &rt,
        Some(&cfg_dir),
        "v20-host".into(),
        &peer_nodes,
        true,
        &extra_remote,
    )
    .await
    .unwrap();
    guard.track(boot.pty.clone());
    assert!(boot.migrated);
    // Zero local blocks reaped (the collided local block:aaaa1111 was re-keyed BEFORE reconcile_boot!).
    assert!(boot.plan.reap().is_empty(), "renamed local block must NOT be reaped: {:?}", boot.plan.reap());
    assert!(boot.plan.delete_checkpoints().is_empty());

    // Backup file created; original layout_tree.json gone; layouts.json untouched!
    assert!(!rt.join(LEGACY_LAYOUT_TREE_FILE).exists());
    assert!(rt.join(LEGACY_LAYOUT_TREE_BACKUP).exists());
    assert!(layouts_path.exists());

    let store = boot.model_store.snapshot();
    assert!(store.check_invariants().is_ok());
    let sess = &store.sessions[0];
    assert_eq!(sess.label, "default");
    assert!(sess.revision >= 42 + REVISION_RESTORE_JUMP);
    let win = &sess.windows[0];
    // v2.0 zoomed_block wins focus so users see the same zoomed screen and invariant 7 holds.
    assert_eq!(win.focused_block_id, Some(BlockId::new("block:bbbb2222")));
    assert_eq!(win.zoomed_block_id, Some(BlockId::new("block:bbbb2222")));
    assert_eq!(win.tiled_zoomed_block_id, Some(BlockId::new("block:bbbb2222")));

    // block:aaaa1111 in store belongs to peer2_node, while the local collision loser got a fresh UUIDv7
    // detached block AND its live PTY was re-keyed!
    let remote_a = store.block(&BlockId::new("block:aaaa1111")).unwrap();
    assert_eq!(remote_a.node_id.as_ref(), Some(&peer2_node));
    assert_eq!(sess.detached_block_ids.len(), 2); // cccc3333 + renamed local aaaa1111
    let renamed_id = sess
        .detached_block_ids
        .iter()
        .find(|id| id.as_str() != "block:cccc3333")
        .expect("renamed collision loser should be detached");
    assert!(
        boot.pty.get_block(renamed_id.as_str()).is_some(),
        "re-keyed local PTY must remain live under its fresh UUIDv7 ID"
    );

    // Offline remote leaf block:dddd4444 preserved with legacy_node_ip.
    let offline_d = store.block(&BlockId::new("block:dddd4444")).unwrap();
    assert_eq!(offline_d.legacy_node_ip.as_deref(), Some("198.51.100.9"));

    for id in [
        "block:bbbb2222",
        "block:cccc3333",
        renamed_id.as_str(),
    ] {
        let _ = boot.pty.reap_block(id).await;
    }
}

#[tokio::test]
async fn e2e_m1_orphan_reap_foreign_preservation_rewrite_home_and_reap_home() {
    let root = tmp_root("reap");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg_dir = root.join("cfg");
    let rt = root.join("rt");

    // 1. Cold boot to establish identity + object_model.json.
    let boot1 = boot_v2_1(
        &rt,
        Some(&cfg_dir),
        "worker-1".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await
    .unwrap();
    guard.track(boot1.pty.clone());
    let my_node = boot1.identity.node_id.clone();
    let retired_hub = NodeId::from("01900000-0000-7000-8000-deadbeef0001");
    let session_id = boot1.model_store.snapshot().sessions[0].session_id.clone();

    // Create 4 blocks:
    // - kept_local: tracked in object_model.json (must survive)
    // - orphan_live: homed on my_node, NOT in object_model.json (must be reaped at boot step 4)
    // - foreign_live: initially homed on my_node, then rewrite_home_node_id -> retired_hub (must survive as foreign!)
    // - foreign_cp: homed on retired_hub, checkpoint only (must survive as foreign!)
    let kept_id = BlockId::from_uuid(mint_uuid_v7());
    let orphan_id = BlockId::from_uuid(mint_uuid_v7());
    let foreign_live_id = BlockId::from_uuid(mint_uuid_v7());
    let foreign_cp_id = BlockId::from_uuid(mint_uuid_v7());

    for (bid, home) in [
        (&kept_id, &my_node),
        (&orphan_id, &my_node),
        (&foreign_live_id, &my_node),
        (&foreign_cp_id, &retired_hub),
    ] {
        boot1
            .pty
            .create_block(CreateBlockOpts {
                block_id: Some(bid.as_str().to_string()),
                home_node_id: Some(home.0.clone()),
                command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
    }

    // Exercise idempotent rewrite_home_node_id on a live shim (C2S_SET_META + checkpoint).
    boot1
        .pty
        .rewrite_home_node_id(foreign_live_id.as_str(), &retired_hub)
        .await
        .unwrap();
    boot1
        .pty
        .rewrite_home_node_id(foreign_live_id.as_str(), &retired_hub)
        .await
        .unwrap();

    // Persist ONLY kept_id in object_model.json.
    boot1
        .model_store
        .mutate_sync(StoreChange::Unrevisioned, |s| {
            s.blocks.push(BlockEntity {
                block_id: kept_id.clone(),
                session_id: session_id.clone(),
                label: "kept".into(),
                creator_name: TERMINAL_CREATOR.into(),
                flavor: TERMINAL_SHELL_FLAVOR.into(),
                host_id: boot1.identity.host_id.clone(),
                node_id: Some(my_node.clone()),
                legacy_node_ip: None,
                options: None,
                created_at_ms: 1000,
                last_exit: None,
            });
            s.sessions[0].detached_block_ids.push(kept_id.clone());
            Ok(())
        })
        .unwrap();

    // Flush checkpoints, then kill ONLY foreign_cp's shim while leaving its checkpoint on disk
    // so it hydrates as a foreign Dormant checkpoint on next boot!
    boot1.pty.flush_checkpoints();
    let cp_sock = rt.join("s");
    for ent in fs::read_dir(&cp_sock).unwrap().flatten() {
        let sp = ent.path();
        if let Ok((_, Some(meta))) = kore_pty::shim::probe_shim_meta(&sp).await {
            if meta.id == foreign_cp_id.as_str() {
                kore_pty::shim::hangup_shim_socket(&sp).await.unwrap();
            }
        }
    }
    drop(boot1);

    // 2. Restart boot_v2_1:
    // - orphan_id MUST be reaped
    // - foreign_live_id and foreign_cp_id MUST be preserved in plan.foreign()
    // - kept_id MUST remain live
    let boot2 = boot_v2_1(
        &rt,
        Some(&cfg_dir),
        "worker-1".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await
    .unwrap();
    guard.track(boot2.pty.clone());
    assert!(boot2.plan.reap().contains(&orphan_id));
    assert!(boot2.pty.get_block(orphan_id.as_str()).is_none());
    assert!(boot2.pty.get_block(kept_id.as_str()).is_some());
    assert!(boot2.pty.get_block(foreign_live_id.as_str()).is_some());
    assert!(boot2.pty.get_block(foreign_cp_id.as_str()).is_some());
    assert_eq!(boot2.plan.foreign().len(), 2);
    assert!(boot2
        .plan
        .foreign()
        .contains(&(foreign_live_id.clone(), retired_hub.clone())));
    assert!(boot2
        .plan
        .foreign()
        .contains(&(foreign_cp_id.clone(), retired_hub.clone())));

    // 3. Reap retired_hub offline (after stopping boot2) — must remove foreign_live + foreign_cp and spare kept_id!
    drop(boot2);
    let (reaped_ptys, deleted_cps) = reap_foreign_home_offline(&rt, &retired_hub).await.unwrap();
    assert_eq!(reaped_ptys, 1);
    assert_eq!(deleted_cps, 1);

    let boot3 = boot_v2_1(
        &rt,
        Some(&cfg_dir),
        "worker-1".into(),
        &BTreeMap::new(),
        false,
        &[],
    )
    .await
    .unwrap();
    guard.track(boot3.pty.clone());
    assert!(boot3.plan.foreign().is_empty());
    assert!(boot3.pty.get_block(kept_id.as_str()).is_some());
    assert!(boot3.pty.get_block(foreign_live_id.as_str()).is_none());
    assert!(boot3.pty.get_block(foreign_cp_id.as_str()).is_none());
    let _ = boot3.pty.reap_block(kept_id.as_str()).await;
}
