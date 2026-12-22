//! Real-PTY E2E tests for v2.1 Milestone M1:
//! - Host & node identity persistence (`host_id` shared across config dir, `node_id` unique UUIDv7)
//! - Caller-minted `block:<uuidv7>`, `home_node_id` in shim/checkpoint, `KORE_BLOCK`/`KORE_SESSION`/`KORE_HOST` env
//! - Sealed boot order (`check_invariants` before touching shims, `reconcile_boot` -> reap/delete -> `applied` -> `persist_restored`)
//! - Crash-restart `+1024` revision jump
//! - v2.0 -> v2.1 migration (8-hex collision re-keying, remote leaf preservation, v2.0 zoom focus preservation, `layout_tree.json.v2_0` backup)
//! - Orphan reap, foreign preservation, `rewrite_home_node_id`, and `reap_foreign_home` (live + offline)

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use kore_daemon::boot::{boot_v2_1, reap_foreign_home_offline};
use kore_daemon::identity::{mint_uuid_v7, NodeIdentity};
use kore_daemon::migrate::{legacy_layout_tree_path, LEGACY_LAYOUT_TREE_BACKUP};
use kore_daemon::model_store::{load_existing_store, object_model_path};
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::fs_sec::{ensure_private_dir, write_private_file_new};
use kore_proto::model::{BlockStatus, PaneSize};
use tower::ServiceExt;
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
                panel_config: None,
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
    let tree_path = legacy_layout_tree_path(&rt);
    fs::create_dir_all(tree_path.parent().unwrap()).unwrap();
    fs::write(
        &tree_path,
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

    // Backup file created in state/; original layout_tree.json gone; layouts.json untouched!
    assert!(!tree_path.exists());
    assert!(tree_path.with_file_name(LEGACY_LAYOUT_TREE_BACKUP).exists());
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
                panel_config: None,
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

/// Regression for C1 + M3 + M4 + Low (stray `<rt>/host_id`):
/// Blocks created via HTTP API (`POST /api/v2/blocks`, `POST /api/v2/layout/split`)
/// persist to `object_model.json`, receive the real `default` `KORE_SESSION`,
/// survive daemon restart without being reaped, and never create `<rt>/host_id`
/// or rewrite `state/layout_tree.json`.
#[tokio::test]
async fn e2e_m1_http_api_blocks_survive_restart_and_get_real_kore_session() {
    let root = tmp_root("http-survive");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let boot1 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(boot1.pty.clone());
    let default_sid = boot1.model_store.snapshot().sessions[0].session_id.clone();

    let st = DaemonState::new(
        "box".into(),
        "box".into(),
        "box".into(),
        "127.0.0.1".into(),
        0,
        "test-tok".into(),
        None,
        None,
        boot1.pty.clone(),
        &rt,
    )
    .with_v2_1(boot1.identity.clone(), boot1.model_store.clone());

    // Low: DaemonState::new must NOT create a stray `<rt>/host_id` file!
    assert!(
        !rt.join("host_id").exists(),
        "stray <runtime_dir>/host_id must not be created"
    );

    let app = build_router(st.clone());

    // 1. POST /api/v2/blocks (non-ephemeral) -> prints KORE_SESSION & KORE_BLOCK.
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/blocks")
                .header("authorization", "Bearer test-tok")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "name": "api-shell",
                        "cwd": "/tmp",
                        "command": ["/bin/sh", "-c", "printf 'KS=%s KB=%s\\n' \"$KORE_SESSION\" \"$KORE_BLOCK\"; sleep 30"]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let b1_id = body["entity_id"].as_str().unwrap().to_string();
    assert!(
        b1_id.starts_with("block:") && b1_id.len() > 20,
        "HTTP create should mint full UUIDv7 block_id, got {b1_id}"
    );

    // 2. POST /api/v2/layout/split -> creates a second local block & registers it.
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/layout/split")
                .header("authorization", "Bearer test-tok")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "anchor": b1_id,
                        "dir": "row",
                        "name": "split-shell",
                        "cwd": "/tmp"
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    let body2: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp2.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let b2_id = body2["block_id"].as_str().unwrap().to_string();

    // 3. Create a third block and DELETE it -> must be removed from object_model.json.
    let resp3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/blocks")
                .header("authorization", "Bearer test-tok")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "name": "temp-del",
                        "cwd": "/tmp",
                        "command": ["/bin/sh", "-c", "sleep 30"]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::OK);
    let body3: serde_json::Value =
        serde_json::from_slice(&to_bytes(resp3.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let b3_id = body3["entity_id"].as_str().unwrap().to_string();

    let del_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v2/blocks/{b3_id}"))
                .header("authorization", "Bearer test-tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);

    // M3: Verify shell in b1 got the real `default` session ID in KORE_SESSION!
    let expected_ks = format!("KS={}", default_sid.as_str());
    let mut saw_ks = false;
    for _ in 0..50 {
        let cap = boot1.pty.capture(&b1_id, 40, false, false).unwrap_or_default();
        if cap.contains(&expected_ks) {
            saw_ks = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_ks, "shell did not receive real KORE_SESSION={default_sid}");

    // N1: v2.0 `state/layout_tree.json` stays persisted while the v2.0 layout API
    // remains active (original `.v2_0` rollback backups are never overwritten).
    assert!(
        legacy_layout_tree_path(&rt).exists(),
        "state/layout_tree.json must keep persisting while v2.0 layout API reads it (N1)"
    );

    // Verify object_model.json on disk already has b1 and b2, and NOT b3.
    let on_disk = load_existing_store(&object_model_path(&rt)).unwrap().unwrap();
    assert!(on_disk.block(&BlockId::new(&b1_id)).is_some());
    assert!(on_disk.block(&BlockId::new(&b2_id)).is_some());
    assert!(on_disk.block(&BlockId::new(&b3_id)).is_none());

    // Restart daemon: BOTH b1 and b2 MUST survive (0 reaps)!
    boot1.pty.flush_checkpoints();
    drop(st);
    drop(boot1);

    let boot2 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(boot2.pty.clone());
    assert!(boot2.plan.reap().is_empty(), "reaped={:?}", boot2.plan.reap());
    assert_eq!(
        boot2.pty.get_block(&b1_id).map(|b| b.status),
        Some(BlockStatus::Running)
    );
    assert_eq!(
        boot2.pty.get_block(&b2_id).map(|b| b.status),
        Some(BlockStatus::Running)
    );
    let _ = boot2.pty.reap_block(&b1_id).await;
    let _ = boot2.pty.reap_block(&b2_id).await;
}

/// Regression for H2: durable `vt/rekeys.json` alias table preserves a re-keyed
/// live shell across restarts even when the shim still reports its old 8-hex ID
/// (e.g. a live pre-v2.1 shim lacking `C2S_SET_META`).
#[tokio::test]
async fn e2e_m1_rekey_alias_survives_restart_without_set_meta() {
    let root = tmp_root("h2-alias");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    // Create a live shim whose internal shim meta stays `block:aaaa1111`.
    let pty1 = PtyManager::boot("v20-host".into(), rt.clone()).await.unwrap();
    guard.track(pty1.clone());
    pty1.create_block(CreateBlockOpts {
        block_id: Some("block:aaaa1111".into()),
        command: Some(vec!["/bin/sh".into(), "-c".into(), "echo H2-ALIVE; sleep 60".into()]),
        ..Default::default()
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    pty1.flush_checkpoints();
    drop(pty1);

    // Record durable rekey alias (exact fallback path taken when C2S_SET_META returns Ok(false)/Err)
    // WITHOUT modifying the running shim's internal meta.
    let new_id = BlockId::from_uuid(mint_uuid_v7());
    let vt_store = kore_pty::store::VtStore::open(&rt).unwrap();
    vt_store.record_rekey_alias("block:aaaa1111", new_id.as_str()).unwrap();

    // Boot v2.1: recover_on_startup MUST map the live shim to `new_id` BEFORE inventory!
    let pty2 = PtyManager::boot("v21-host".into(), rt.clone()).await.unwrap();
    guard.track(pty2.clone());
    assert_eq!(
        pty2.get_block(new_id.as_str()).map(|b| b.status),
        Some(BlockStatus::Running),
        "live shim must attach under rekeyed UUIDv7 ID via rekeys.json"
    );
    assert!(
        pty2.get_block("block:aaaa1111").is_none(),
        "old 8-hex ID must not appear as a separate local block"
    );
    drop(pty2);

    // Also verify full boot_v2_1 preserves the aliased live shell across restarts!
    let boot = boot_v2_1(&rt, Some(&cfg), "v21-host".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(boot.pty.clone());
    assert!(boot.plan.reap().is_empty());
    assert_eq!(
        boot.pty.get_block(new_id.as_str()).map(|b| b.status),
        Some(BlockStatus::Running)
    );
    let _ = boot.pty.reap_block(new_id.as_str()).await;
}

/// Regression for H3 (probe P7): `rewrite_home_node_id` pairs updated metadata
/// with a fresh snapshot so terminal output produced after the prior checkpoint
/// (`LINE-B`) is never skipped on re-attach.
#[tokio::test]
async fn e2e_m1_rewrite_home_node_id_preserves_output_after_checkpoint() {
    let root = tmp_root("h3-rewrite");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let rt = root.join("rt");

    let pty = PtyManager::boot("n".into(), rt.clone()).await.unwrap();
    guard.track(pty.clone());
    let id = BlockId::from_uuid(mint_uuid_v7());
    pty.create_block(CreateBlockOpts {
        block_id: Some(id.as_str().into()),
        home_node_id: Some("01900000-0000-7000-8000-00000000aaaa".into()),
        command: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo LINE-A; sleep 1; echo LINE-B; sleep 60".into(),
        ]),
        ..Default::default()
    })
    .await
    .unwrap();
    for _ in 0..50 {
        if pty.capture(id.as_str(), 40, false, false).unwrap_or_default().contains("LINE-A") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pty.flush_checkpoints(); // snapshot holds LINE-A only
    for _ in 0..100 {
        if pty.capture(id.as_str(), 40, false, false).unwrap_or_default().contains("LINE-B") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pty.rewrite_home_node_id(id.as_str(), &NodeId::from("01900000-0000-7000-8000-00000000bbbb"))
        .await
        .unwrap();
    drop(pty);

    let pty2 = PtyManager::boot("n".into(), rt.clone()).await.unwrap();
    guard.track(pty2.clone());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cap = pty2.capture(id.as_str(), 40, false, false).unwrap_or_default();
    assert!(cap.contains("LINE-A"), "expected LINE-A in capture: {cap:?}");
    assert!(cap.contains("LINE-B"), "expected LINE-B in capture (H3): {cap:?}");
    let _ = pty2.reap_block(id.as_str()).await;
}

/// Regression for M1 (probe P10): re-keying a block with a near-4 KiB cwd
/// succeeds on the first boot without failing `SET_META` or leaking checkpoints.
#[tokio::test]
async fn e2e_m1_rekey_long_cwd_succeeds_and_leaves_no_orphans() {
    let root = tmp_root("m1-longcwd");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let mut deep = root.join("d");
    while deep.to_string_lossy().len() + 201 < 3920 {
        deep = deep.join("x".repeat(200));
    }
    fs::create_dir_all(&deep).unwrap();

    let pre = PtyManager::boot("v20-host".into(), rt.clone()).await.unwrap();
    guard.track(pre.clone());
    pre.create_block(CreateBlockOpts {
        block_id: Some("block:aaaa1111".into()),
        cwd: Some(deep.to_string_lossy().to_string()),
        command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 60".into()]),
        ..Default::default()
    })
    .await
    .unwrap();
    pre.flush_checkpoints();
    drop(pre);

    let tree = json!({
        "revision": 3,
        "focused_block": "block:aaaa1111",
        "remote_blocks": { "block:aaaa1111": "198.51.100.2" },
        "root": { "type": "leaf", "block_id": "block:aaaa1111" }
    });
    let tree_path = legacy_layout_tree_path(&rt);
    fs::create_dir_all(tree_path.parent().unwrap()).unwrap();
    fs::write(&tree_path, serde_json::to_vec(&tree).unwrap()).unwrap();

    let peer = NodeId::from("01900000-0000-7000-8000-000000000002");
    let mut peers = BTreeMap::new();
    peers.insert("198.51.100.2".to_string(), peer.clone());
    let extra = vec![LegacyBlock {
        block_id: BlockId::new("block:aaaa1111"),
        label: "remote-a".into(),
        host_id: HostId::from("00000000-0000-4000-8000-000000000099"),
        node_id: peer,
        created_at_ms: 1,
    }];

    let b = boot_v2_1(&rt, Some(&cfg), "h".into(), &peers, true, &extra)
        .await
        .expect("long-cwd rekey must succeed on first boot");
    guard.track(b.pty.clone());
    assert!(b.plan.reap().is_empty());
    assert_eq!(b.pty.list_blocks().len(), 1);
    let meta_files: Vec<_> = fs::read_dir(rt.join("vt"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".meta.json"))
        .collect();
    assert_eq!(meta_files.len(), 1, "must not leave orphan checkpoint files");
    let live_id = b.pty.list_blocks()[0].id.clone();
    let _ = b.pty.reap_block(&live_id).await;
}

/// Regression for M2 (probe P3): `reap --home` rejects invalid UUIDs, refuses
/// this daemon's own `node_id`, and never reaps blocks referenced in `object_model.json`.
#[tokio::test]
async fn e2e_m1_reap_home_rejects_self_invalid_uuid_and_protects_store_blocks() {
    let root = tmp_root("m2-reap");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let b1 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b1.pty.clone());
    let me = b1.identity.node_id.clone();
    let sid = b1.model_store.snapshot().sessions[0].session_id.clone();
    let kept = BlockId::from_uuid(mint_uuid_v7());
    b1.pty
        .create_block(CreateBlockOpts {
            block_id: Some(kept.as_str().into()),
            home_node_id: Some(me.0.clone()),
            command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 60".into()]),
            ..Default::default()
        })
        .await
        .unwrap();
    b1.model_store
        .mutate_sync(StoreChange::Unrevisioned, |s| {
            s.blocks.push(BlockEntity {
                block_id: kept.clone(),
                session_id: sid.clone(),
                label: "kept".into(),
                creator_name: TERMINAL_CREATOR.into(),
                flavor: TERMINAL_SHELL_FLAVOR.into(),
                host_id: s.host_id.clone(),
                node_id: Some(s.node_id.clone()),
                legacy_node_ip: None,
                options: None,
                panel_config: None,
                created_at_ms: 1,
                last_exit: None,
            });
            s.sessions[0].detached_block_ids.push(kept.clone());
            Ok(())
        })
        .unwrap();

    // Direct manager call rejects own node_id and invalid UUID.
    assert!(b1.pty.reap_foreign_home(&me, &BTreeSet::new()).await.is_err());
    assert!(b1
        .pty
        .reap_foreign_home(&NodeId::from("not-a-uuid"), &BTreeSet::new())
        .await
        .is_err());

    // HTTP endpoint returns 400 bad_request for own node_id and invalid UUID.
    let st = DaemonState::new(
        "box".into(),
        "box".into(),
        "box".into(),
        "127.0.0.1".into(),
        0,
        "tok".into(),
        None,
        None,
        b1.pty.clone(),
        &rt,
    )
    .with_v2_1(b1.identity.clone(), b1.model_store.clone());
    let app = build_router(st);

    for bad_home in [me.0.as_str(), "not-a-uuid"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v2/daemon/reap-foreign")
                    .header("authorization", "Bearer tok")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&json!({ "home_node_id": bad_home })).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "home={bad_home}");
    }

    assert!(b1.pty.get_block(kept.as_str()).is_some(), "kept block must still be alive");
    drop(b1);

    // Offline reap also rejects own node_id and invalid UUID!
    assert!(reap_foreign_home_offline(&rt, &me).await.is_err());
    assert!(reap_foreign_home_offline(&rt, &NodeId::from("bad-uuid")).await.is_err());

    let b2 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b2.pty.clone());
    assert!(b2.pty.get_block(kept.as_str()).is_some());
    let _ = b2.pty.reap_block(kept.as_str()).await;
}

/// Regression for M4 (probe P9): a second migration after moving
/// `object_model.json` aside never overwrites the original `layout_tree.json.v2_0`.
#[tokio::test]
async fn e2e_m1_remigration_preserves_original_v2_0_backup() {
    let root = tmp_root("m4-backup");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let pre = PtyManager::boot("h".into(), rt.clone()).await.unwrap();
    guard.track(pre.clone());
    pre.create_block(CreateBlockOpts {
        block_id: Some("block:aaaa1111".into()),
        command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
        ..Default::default()
    })
    .await
    .unwrap();
    pre.flush_checkpoints();
    drop(pre);

    let tree_path = legacy_layout_tree_path(&rt);
    fs::create_dir_all(tree_path.parent().unwrap()).unwrap();
    let orig = json!({
        "revision": 9,
        "focused_block": "block:aaaa1111",
        "root": { "type": "leaf", "block_id": "block:aaaa1111" },
        "ORIGINAL": true
    });
    fs::write(&tree_path, serde_json::to_vec(&orig).unwrap()).unwrap();

    let b1 = boot_v2_1(&rt, Some(&cfg), "h".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b1.pty.clone());
    drop(b1);

    // Operator moves object_model.json aside and a second tree appears at state/layout_tree.json.
    fs::write(&tree_path, br#"{"revision":1,"root":null}"#).unwrap();
    fs::rename(object_model_path(&rt), rt.join("object_model.json.aside")).unwrap();

    let b2 = boot_v2_1(&rt, Some(&cfg), "h".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b2.pty.clone());
    let orig_bak = fs::read_to_string(tree_path.with_file_name(LEGACY_LAYOUT_TREE_BACKUP)).unwrap();
    assert!(
        orig_bak.contains("ORIGINAL"),
        "original .v2_0 rollback backup must never be overwritten"
    );
    assert!(
        tree_path.with_file_name("layout_tree.json.v2_0.1").exists(),
        "second migration backup should be written to .v2_0.1"
    );
    let _ = b2.pty.reap_block("block:aaaa1111").await;
}

/// Regression for Low (probe P6): 16 concurrent identity boots converge to one
/// `host_id` and a pre-existing zero-byte `host_id` recovers cleanly.
#[test]
fn e2e_m1_identity_race_and_empty_file_recovery() {
    let root = tmp_root("id-race");
    let cfg = root.join("cfg");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
    let hs: Vec<_> = (0..16)
        .map(|i| {
            let cfg = cfg.clone();
            let rt = root.join(format!("rt{i}"));
            let b = barrier.clone();
            std::thread::spawn(move || {
                b.wait();
                NodeIdentity::load_or_init(&rt, Some(&cfg), format!("n{i}"))
            })
        })
        .collect();
    let results: Vec<_> = hs.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(results.iter().all(|r| r.is_ok()), "concurrent boots failed: {results:?}");
    let hosts: BTreeSet<_> = results
        .iter()
        .map(|r| r.as_ref().unwrap().host_id.0.clone())
        .collect();
    let nodes: BTreeSet<_> = results
        .iter()
        .map(|r| r.as_ref().unwrap().node_id.0.clone())
        .collect();
    assert_eq!(hosts.len(), 1);
    assert_eq!(nodes.len(), 16);

    // Pre-existing 0-byte host_id file (from an old crash) recovers cleanly instead of blocking boot.
    let cfg2 = root.join("cfg2");
    fs::create_dir_all(&cfg2).unwrap();
    write_private_file_new(&cfg2.join("host_id"), b"").unwrap();
    let recovered = NodeIdentity::load_or_init(&root.join("rtx"), Some(&cfg2), "x".into())
        .expect("empty host_id file should recover cleanly");
    assert!(Uuid::parse_str(&recovered.host_id.0).is_ok());
    let _ = fs::remove_dir_all(&root);
}

/// Regression for M1 r2 N1: after v2.0 -> v2.1 upgrade, `GET /api/v2/layout/tree`
/// preserves the migrated v2.0 split layout and revision, AND subsequent layout
/// edits survive restarts while `.v2_0` rollback backup remains untouched.
#[tokio::test]
async fn e2e_m1_r2_layout_tree_preserved_across_upgrade_and_restart() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let root = tmp_root("r2-n1-layout");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let pre = PtyManager::boot("box".into(), rt.clone()).await.unwrap();
    guard.track(pre.clone());
    let a = pre
        .create_block(CreateBlockOpts {
            block_id: Some("block:1111aaaa".into()),
            command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
            ..Default::default()
        })
        .await
        .unwrap();
    let b = pre
        .create_block(CreateBlockOpts {
            block_id: Some("block:2222bbbb".into()),
            command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
            ..Default::default()
        })
        .await
        .unwrap();
    pre.flush_checkpoints();
    drop(pre);

    // Seed v2.0 `state/layout_tree.json` with rev=42, col split 0.30, focused on `b`.
    let tree_path = legacy_layout_tree_path(&rt);
    fs::create_dir_all(tree_path.parent().unwrap()).unwrap();
    let seeded = json!({
        "revision": 42,
        "focused_block": b.id,
        "zoomed_block": null,
        "root": {
            "type": "split",
            "id": "s1",
            "dir": "col",
            "ratio": 0.30,
            "a": { "type": "leaf", "block_id": a.id },
            "b": { "type": "leaf", "block_id": b.id }
        }
    });
    fs::write(&tree_path, serde_json::to_vec(&seeded).unwrap()).unwrap();

    // Boot 1 (upgrade): `boot_v2_1` renames `state/layout_tree.json` -> `.v2_0`.
    let b1 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b1.pty.clone());
    let st1 = DaemonState::new(
        "box".into(),
        "box".into(),
        "box".into(),
        "127.0.0.1".into(),
        0,
        "tok".into(),
        None,
        None,
        b1.pty.clone(),
        &rt,
    )
    .with_v2_1(b1.identity.clone(), b1.model_store.clone());
    let app1 = build_router(st1.clone());
    let resp = app1
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v2/layout/tree")
                .header("authorization", "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let v1: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(v1["tree"]["revision"].as_u64(), Some(42));
    assert_eq!(v1["tree"]["root"]["dir"].as_str(), Some("col"));
    assert_eq!(v1["tree"]["focused_block"].as_str(), Some(b.id.as_str()));

    // Mutate focus to `a` via API (rev 42 -> 43), then restart daemon!
    let resp_f = app1
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v2/layout/focus")
                .header("authorization", "Bearer tok")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&json!({ "target": a.id })).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_f.status(), StatusCode::OK);
    drop(st1);
    drop(b1);

    // Boot 2 (restart): edits MUST survive, and `.v2_0` rollback copy MUST remain untouched!
    let b2 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b2.pty.clone());
    let st2 = DaemonState::new(
        "box".into(),
        "box".into(),
        "box".into(),
        "127.0.0.1".into(),
        0,
        "tok".into(),
        None,
        None,
        b2.pty.clone(),
        &rt,
    )
    .with_v2_1(b2.identity.clone(), b2.model_store.clone());
    let app2 = build_router(st2);
    let resp2 = app2
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v2/layout/tree")
                .header("authorization", "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body2 = axum::body::to_bytes(resp2.into_body(), 1 << 20).await.unwrap();
    let v2: serde_json::Value = serde_json::from_slice(&body2).unwrap();
    assert_eq!(v2["tree"]["revision"].as_u64(), Some(43));
    assert_eq!(v2["tree"]["focused_block"].as_str(), Some(a.id.as_str()));
    let bak: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(tree_path.with_file_name(LEGACY_LAYOUT_TREE_BACKUP)).unwrap(),
    )
    .unwrap();
    assert_eq!(bak["revision"].as_u64(), Some(42));
    assert_eq!(bak["focused_block"].as_str(), Some(b.id.as_str()));
    let _ = b2.pty.reap_block(&a.id).await;
    let _ = b2.pty.reap_block(&b.id).await;
}

/// Regression for M1 r2 N2 (ephemeral blocks survive restart) + N3 (corrupt or
/// wrong-mode `rekeys.json` fails boot closed) + N4 (failed promote rolls back).
#[tokio::test]
async fn e2e_m1_r2_ephemeral_survives_restart_and_rekeys_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let root = tmp_root("r2-n2n3");
    let mut guard = common::TestRuntimeGuard::new(root.clone());
    let cfg = root.join("cfg");
    let rt = root.join("rt");

    let b1 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b1.pty.clone());
    let st1 = DaemonState::new(
        "box".into(),
        "box".into(),
        "box".into(),
        "127.0.0.1".into(),
        0,
        "tok".into(),
        None,
        None,
        b1.pty.clone(),
        &rt,
    )
    .with_v2_1(b1.identity.clone(), b1.model_store.clone());

    // N2: create ephemeral block (like `kore run --wait`) and register it in store.
    let (bid, sid) = st1.mint_local_block_ids();
    let blk = st1
        .pty
        .create_block(CreateBlockOpts {
            block_id: bid,
            home_node_id: Some(b1.identity.node_id.0.clone()),
            session_id: sid,
            name: Some("ephem-job".into()),
            command: Some(vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()]),
            ephemeral: true,
            ..Default::default()
        })
        .await
        .unwrap();
    st1.model_register_local_block_async(blk.clone()).await.unwrap();
    // N4: if `object_model.json` persist fails during `promote` (even as root,
    // replacing the target path with a directory makes rename fail with EISDIR),
    // the PTY block MUST roll back to `ephemeral=true` so state matches the 500.
    {
        use tower::ServiceExt;
        let om = object_model_path(&rt);
        let om_saved = rt.join("object_model.json.n4bak");
        fs::rename(&om, &om_saved).unwrap();
        fs::create_dir(&om).unwrap();
        let app_n4 = build_router(st1.clone());
        let resp = app_n4
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/api/v2/blocks/promote")
                    .header("authorization", "Bearer tok")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(
                        serde_json::to_vec(&json!({ "name": blk.id })).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        fs::remove_dir(&om).unwrap();
        fs::rename(&om_saved, &om).unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::INTERNAL_SERVER_ERROR);
        assert!(
            st1.pty.get_block(&blk.id).unwrap().ephemeral,
            "failed promote must roll back ephemeral=true (N4)"
        );
    }
    drop(st1);
    drop(b1);

    // Reboot: ephemeral block MUST survive (`reap=[]`, status Running).
    let b2 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b2.pty.clone());
    assert!(b2.plan.reap().is_empty(), "ephemeral block must not be reaped: {:?}", b2.plan.reap());
    let recovered = b2.pty.get_block(&blk.id).expect("ephemeral block lost across restart");
    assert!(recovered.ephemeral, "ephemeral flag must persist across daemon restart");
    drop(b2);

    // N3a: corrupt `vt/rekeys.json` MUST fail boot cleanly!
    let rekeys = rt.join("vt").join("rekeys.json");
    write_private_file_new(&rekeys, b"{not valid json").unwrap();
    assert!(
        boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
            .await
            .is_err(),
        "corrupt rekeys.json must fail boot"
    );

    // N3b: wrong-mode (0644) `vt/rekeys.json` MUST fail boot cleanly!
    fs::write(&rekeys, b"{}").unwrap();
    fs::set_permissions(&rekeys, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
            .await
            .is_err(),
        "0644 rekeys.json must fail boot"
    );

    // Cleanup valid state and reap block.
    fs::remove_file(&rekeys).unwrap();
    let b3 = boot_v2_1(&rt, Some(&cfg), "box".into(), &BTreeMap::new(), false, &[])
        .await
        .unwrap();
    guard.track(b3.pty.clone());
    let _ = b3.pty.reap_block(&blk.id).await;
}

/// Regression for M1 r2 L2 (concurrent alias removal), L3 (reverse-order chain
/// collapse), L6 (non-canonical UUID normalization), and L7 (monotonic `.v2_0.<n>`).
#[tokio::test]
async fn e2e_m1_r2_rekeys_concurrency_uuid_norm_and_monotonic_backups() {
    use kore_pty::store::VtStore;

    let root = tmp_root("r2-lows");
    let rt = root.join("rt");
    let store = VtStore::open(&rt).unwrap();

    // L3: reverse-order chain collapse (`B->C` then `A->B` => `A->C`).
    store.record_rekey_alias("block:b", "block:c").unwrap();
    store.record_rekey_alias("block:a", "block:b").unwrap();
    let m = store.load_rekey_aliases().unwrap();
    assert_eq!(m.get("block:a").map(String::as_str), Some("block:c"));
    assert_eq!(m.get("block:b").map(String::as_str), Some("block:c"));
    store.remove_rekey_aliases_for("block:c");
    assert!(store.load_rekey_aliases().unwrap().is_empty());

    // L2: 64 concurrent removals must lose zero updates.
    for i in 0..64usize {
        store
            .record_rekey_alias(&format!("old-{i}"), &format!("new-{i}"))
            .unwrap();
    }
    let store_arc = std::sync::Arc::new(store);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(64));
    let hs: Vec<_> = (0..64usize)
        .map(|i| {
            let s = store_arc.clone();
            let b = barrier.clone();
            std::thread::spawn(move || {
                b.wait();
                s.remove_rekey_aliases_for(&format!("new-{i}"));
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    assert!(
        store_arc.load_rekey_aliases().unwrap().is_empty(),
        "concurrent remove_rekey_aliases_for lost updates"
    );

    // L6: simple (no hyphens) and braced forms of own node_id are rejected by offline reap.
    let cfg = root.join("cfg");
    let ident = NodeIdentity::load_or_init(&rt, Some(&cfg), "n".into()).unwrap();
    let own_uuid = Uuid::parse_str(&ident.node_id.0).unwrap();
    for form in [
        own_uuid.simple().to_string(),
        own_uuid.braced().to_string(),
        own_uuid.urn().to_string(),
        own_uuid.hyphenated().to_string().to_uppercase(),
    ] {
        assert!(
            reap_foreign_home_offline(&rt, &NodeId::from(form.as_str()))
                .await
                .is_err(),
            "non-canonical own node_id form {form} must be rejected"
        );
    }

    // L7: monotonic `.v2_0.<max+1>` even after deleting `.v2_0.1`.
    let lt = legacy_layout_tree_path(&rt);
    fs::create_dir_all(lt.parent().unwrap()).unwrap();
    for tag in ["RUN0", "RUN1", "RUN2", "RUN3"] {
        fs::write(&lt, tag).unwrap();
        kore_daemon::migrate::backup_legacy_layout_tree(&lt).unwrap();
    }
    fs::remove_file(lt.with_file_name("layout_tree.json.v2_0.1")).unwrap();
    fs::write(&lt, "RUN4").unwrap();
    kore_daemon::migrate::backup_legacy_layout_tree(&lt).unwrap();
    assert!(!lt.with_file_name("layout_tree.json.v2_0.1").exists());
    assert_eq!(
        fs::read_to_string(lt.with_file_name("layout_tree.json.v2_0.4")).unwrap(),
        "RUN4"
    );
    let _ = fs::remove_dir_all(&root);
}
