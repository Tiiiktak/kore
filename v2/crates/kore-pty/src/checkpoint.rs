//! `VtStore` checkpoint persistence, live shim recovery, and dormant block hydration.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use anyhow::Result;
use kore_proto::model::{BlockInfo, BlockStatus, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::terminal_event::ProgramStatusState;
use kore_vt::create_engine;
use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

use crate::binder::probe_agent_binding;
use crate::manager::PtyManager;
use crate::osc7577::Osc7577Scanner;
use crate::ring::ByteRing;
use crate::shim::probe_shim_meta;
use crate::store::StoredBlockMeta;
use crate::types::{
    apply_shim_canonical_echo, default_shell_cmd, sock_path_for, unix_now, BellScanner,
    ClipboardRing, ManagedBlock, Osc133CommandTracker, Osc52Scanner, ShimCtrl, ShimInput,
    DEFAULT_RING_BYTES, DEFAULT_SCROLLBACK_LINES, SHIM_INPUT_QUEUE_CAP,
};

impl PtyManager {
    pub(crate) async fn recover_on_startup(self: &Arc<Self>) -> Result<()> {
        // Verify and load rekey aliases BEFORE touching any shim socket so a
        // corrupt or wrong-mode `rekeys.json` aborts boot cleanly (N3).
        let rekey_aliases = self.store.load_rekey_aliases()?;
        let mut checkpoints: HashMap<String, (StoredBlockMeta, Option<ViewportSnapshot>)> =
            HashMap::new();
        for (meta, snap) in self.store.load_all() {
            checkpoints.insert(meta.id.clone(), (meta, snap));
        }

        let mut live_ids = HashSet::new();
        let sock_dir = self.runtime_dir.join("s");
        if let Ok(entries) = fs::read_dir(&sock_dir) {
            for ent in entries.flatten() {
                let sp = ent.path();
                if sp.extension().and_then(|e| e.to_str()) != Some("sock") {
                    continue;
                }
                match probe_shim_meta(&sp).await {
                    Ok((bin, Some(meta))) if bin.child_alive => {
                        // Apply durable re-key alias table (for v2.0 shims without C2S_SET_META
                        // or shims that rejected SET_META) BEFORE building inventory.
                        let effective_id = rekey_aliases
                            .get(&meta.id)
                            .cloned()
                            .unwrap_or_else(|| meta.id.clone());
                        live_ids.insert(effective_id.clone());
                        let size = PaneSize::clamped(bin.cols, bin.rows, 0, 0);
                        let mut vt = create_engine(size, DEFAULT_SCROLLBACK_LINES);
                        let mut ring = ByteRing::new(DEFAULT_RING_BYTES);
                        let mut since_seq = 0u64;
                        let mut custom_title = String::new();
                        let mut title_source = String::new();
                        let mut resume_token = String::new();
                        let mut resume_records = Vec::new();
                        let mut home_node_id = meta.home_node_id.clone();
                        let mut window_id = None;
                        if let Some((cp_meta, snap_opt)) = checkpoints.get(&effective_id) {
                            custom_title = cp_meta.custom_title.clone();
                            title_source = cp_meta.title_source.clone();
                            resume_token = cp_meta.resume_token.clone();
                            resume_records = cp_meta.resume_records.clone();
                            window_id = cp_meta.window_id.clone();
                            if home_node_id.is_none() {
                                home_node_id = cp_meta.home_node_id.clone();
                            }
                            if let Some(snap) = snap_opt {
                                vt.restore_snapshot(snap);
                                since_seq = cp_meta.checkpoint_seq;
                                ring.set_watermark(since_seq);
                            }
                        }
                        let (cwd_live, agent) = if bin.child_pid > 0 {
                            probe_agent_binding(bin.child_pid, bin.fg_pgid)
                        } else {
                            (None, None)
                        };
                        let now = unix_now();
                        let title = if !custom_title.is_empty() {
                            custom_title.clone()
                        } else if !vt.title().is_empty() {
                            vt.title().to_string()
                        } else {
                            meta.name.clone()
                        };
                        let info = BlockInfo {
                            id: effective_id.clone(),
                            name: meta.name.clone(),
                            session_id: meta.session_id.clone(),
                            host_id: self.host_id.clone(),
                            cwd: cwd_live.unwrap_or_else(|| meta.cwd.clone()),
                            title,
                            custom_title,
                            title_source,
                            status: BlockStatus::Running,
                            size,
                            seq: ring.head_seq(),
                            pid: Some(bin.child_pid),
                            fg_process: String::new(),
                            fg_pid: None,
                            exit_code: None,
                            ephemeral: meta.ephemeral,
                            agent,
                            created_at: if meta.created_at > 0 { meta.created_at } else { now },
                            updated_at: now,
                        };
                        let (tx, _) = broadcast::channel(256);
                        let (input_tx, input_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
                        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<ShimCtrl>();
                        let input_writing = Arc::new(AtomicBool::new(false));
                        let blk = ManagedBlock {
                            info,
                            command: if meta.command.is_empty() {
                                default_shell_cmd()
                            } else {
                                meta.command
                            },
                            sock_path: sp.clone(),
                            vt,
                            ring,
                            tx,
                            input_tx: Some(input_tx),
                            ctrl_tx: Some(ctrl_tx),
                            input_writing: Arc::clone(&input_writing),
                            lease: None,
                            fg_pgid: bin.fg_pgid,
                            shim_mode_bits: bin.mode_bits,
                            waking: false,
                            last_output_at: None,
                            last_fg_owner_at: None,
                            cached_fg_owner: None,
                            resume_token: resume_token.clone(),
                            home_node_id,
                            window_id,
                            agent_profile: None,
                            program_status: ProgramStatusState::default(),
                            osc7577: Osc7577Scanner::with_state(resume_token, resume_records),
                            bell_scanner: BellScanner::default(),
                            osc52: Osc52Scanner::default(),
                            clipboard: ClipboardRing::default(),
                            command_history: Osc133CommandTracker::default(),
                        };
                        // Insert BEFORE spawning pump so initial AttachAck/Data never race `None`!
                        self.blocks
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(effective_id.clone(), blk);
                        self.spawn_shim_pump(
                            effective_id.clone(),
                            sp,
                            since_seq,
                            input_rx,
                            ctrl_rx,
                            input_writing,
                        );
                        info!(
                            block_id = %effective_id,
                            shim_meta_id = %meta.id,
                            pid = bin.child_pid,
                            "re-attached live immortal shim"
                        );
                    }
                    Ok((bin, _)) if !bin.child_alive => {
                        let _ = fs::remove_file(&sp);
                    }
                    Ok((bin, None)) => {
                        warn!(
                            sock = %sp.display(),
                            pid = bin.child_pid,
                            "live shim reported empty/unparseable metadata; leaving socket untouched"
                        );
                    }
                    Ok(_) => {}
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains("Connection refused") || msg.contains("No such file") {
                            let _ = fs::remove_file(&sp);
                        } else {
                            warn!(sock = %sp.display(), error = %msg, "leaving shim socket untouched after probe error");
                        }
                    }
                }
            }
        }

        // Hydrate remaining checkpoints as dormant blocks (skipping any ID
        // already re-attached live or superseded by a durable rekey alias).
        for (id, (meta, snap_opt)) in checkpoints {
            if live_ids.contains(&id) || rekey_aliases.contains_key(&id) {
                continue;
            }
            let size = meta.size;
            let mut vt = create_engine(size, DEFAULT_SCROLLBACK_LINES);
            let mut ring = ByteRing::new(DEFAULT_RING_BYTES);
            if let Some(snap) = &snap_opt {
                vt.restore_snapshot(snap);
            }
            ring.set_watermark(meta.checkpoint_seq);
            let (tx, _) = broadcast::channel(256);
            let title = if !meta.custom_title.is_empty() {
                meta.custom_title.clone()
            } else {
                snap_opt
                    .as_ref()
                    .map(|s| s.title.clone())
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| meta.name.clone())
            };
            let info = BlockInfo {
                id: id.clone(),
                name: meta.name.clone(),
                session_id: meta.session_id.clone(),
                host_id: self.host_id.clone(),
                cwd: meta.cwd.clone(),
                title,
                custom_title: meta.custom_title.clone(),
                title_source: meta.title_source.clone(),
                status: BlockStatus::Dormant,
                size,
                seq: meta.checkpoint_seq,
                pid: None,
                fg_process: String::new(),
                fg_pid: None,
                exit_code: None,
                ephemeral: false,
                agent: None,
                created_at: meta.created_at,
                updated_at: meta.updated_at,
            };
            let blk = ManagedBlock {
                info,
                command: if meta.command.is_empty() {
                    default_shell_cmd()
                } else {
                    meta.command
                },
                sock_path: sock_path_for(&self.runtime_dir, &id),
                vt,
                ring,
                tx,
                input_tx: None,
                ctrl_tx: None,
                input_writing: Arc::new(AtomicBool::new(false)),
                lease: None,
                fg_pgid: 0,
                shim_mode_bits: 0,
                waking: false,
                last_output_at: None,
                last_fg_owner_at: None,
                cached_fg_owner: None,
                resume_token: meta.resume_token.clone(),
                home_node_id: meta.home_node_id.clone(),
                window_id: meta.window_id.clone(),
                agent_profile: None,
                program_status: ProgramStatusState::default(),
                osc7577: Osc7577Scanner::with_state(meta.resume_token, meta.resume_records),
                bell_scanner: BellScanner::default(),
                osc52: Osc52Scanner::default(),
                clipboard: ClipboardRing::default(),
                command_history: Osc133CommandTracker::default(),
            };
            self.blocks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id, blk);
        }
        Ok(())
    }

    pub(crate) fn build_checkpoint(blk: &ManagedBlock) -> (StoredBlockMeta, ViewportSnapshot) {
        let meta = StoredBlockMeta {
            id: blk.info.id.clone(),
            name: blk.info.name.clone(),
            session_id: blk.info.session_id.clone(),
            cwd: blk.info.cwd.clone(),
            command: blk.command.clone(),
            provider: blk
                .info
                .agent
                .as_ref()
                .map(|a| a.provider.clone())
                .unwrap_or_else(|| "shell".into()),
            custom_title: blk.info.custom_title.clone(),
            title_source: blk.info.title_source.clone(),
            size: blk.info.size,
            checkpoint_seq: blk.info.seq,
            created_at: blk.info.created_at,
            updated_at: blk.info.updated_at,
            resume_token: blk.resume_token.clone(),
            resume_records: blk.osc7577.records().to_vec(),
            home_node_id: blk.home_node_id.clone(),
            window_id: blk.window_id.clone(),
        };
        let mut snap = blk.vt.viewport_snapshot(blk.info.seq, true);
        apply_shim_canonical_echo(&mut snap, blk.shim_mode_bits);
        (meta, snap)
    }

    pub(crate) fn save_checkpoint_pair(&self, meta: &StoredBlockMeta, snap: &ViewportSnapshot) {
        if let Err(e) = self.store.save(meta, snap) {
            warn!(block_id = %meta.id, error = %e, "checkpoint save failed");
        }
    }

    /// Persist CRC32 checkpoints one block at a time (dropping lock before zlib + disk I/O!).
    pub fn flush_checkpoints(&self) {
        let ids: Vec<String> = {
            let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            map.values()
                .filter(|b| !b.info.ephemeral && b.info.status != BlockStatus::Exited)
                .map(|b| b.info.id.clone())
                .collect()
        };
        for id in ids {
            let item = {
                let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
                map.get(&id).map(Self::build_checkpoint)
            };
            if let Some((meta, snap)) = item {
                self.save_checkpoint_pair(&meta, &snap);
            }
        }
    }

    /// Reap exited blocks matching `pred` past `grace_secs` so aborted commands
    /// and auto-closed shells never linger in `PtyManager`.
    pub fn sweep_exited_matching<F>(&self, grace_secs: u64, pred: F) -> Vec<String>
    where
        F: Fn(&BlockInfo) -> bool,
    {
        let now = unix_now();
        let stale: Vec<String> = {
            let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            map.values()
                .filter(|b| {
                    b.info.status == BlockStatus::Exited
                        && now.saturating_sub(b.info.updated_at) >= grace_secs
                        && pred(&b.info)
                })
                .map(|b| b.info.id.clone())
                .collect()
        };
        let mut reaped = Vec::new();
        for id in stale {
            // Re-verify under lock before killing so a concurrent `wake_block` transitioning
            // the block back to `Running` is never killed by a stale sweep candidate.
            let still_eligible = {
                let map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
                map.get(&id).is_some_and(|b| {
                    b.info.status == BlockStatus::Exited
                        && !b.waking
                        && unix_now().saturating_sub(b.info.updated_at) >= grace_secs
                        && pred(&b.info)
                })
            };
            if still_eligible && self.kill_block(&id).is_ok() {
                reaped.push(id);
            }
        }
        reaped
    }

    /// Reap exited ephemeral blocks past `grace_secs` so aborted `run --wait` commands never leak.
    pub fn sweep_exited_ephemeral(&self, grace_secs: u64) -> Vec<String> {
        self.sweep_exited_matching(grace_secs, |b| b.ephemeral)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use uuid::Uuid;

    use super::*;
    use crate::store::VtStore;
    use crate::types::ServerEnv;

    fn test_manager(tag: &str) -> (PtyManager, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "kore-pty-{tag}-{}-{}",
            std::process::id(),
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
        let store = VtStore::open(&dir).unwrap();
        let (global_tx, _) = broadcast::channel(64);
        let mgr = PtyManager {
            host_id: "host-init".into(),
            runtime_dir: dir.clone(),
            shim_bin: PathBuf::from("/bin/false"),
            store,
            server_env: Mutex::new(ServerEnv {
                server_url: String::new(),
                host_id: "host-init".into(),
                node_label: String::new(),
                node_ip: String::new(),
            }),
            blocks: Arc::new(Mutex::new(HashMap::new())),
            global_tx,
        };
        (mgr, dir)
    }

    #[test]
    fn set_server_env_injects_kore_identity_vars() {
        let (mgr, dir) = test_manager("env");
        mgr.set_server_env("http://198.51.100.5:8198".into(), "node-gpu-01".into());
        let env = mgr.build_block_env(
            "block:abcd1234",
            "session:01900000-0000-7000-8000-000000000001",
            Some("window:01900000-0000-7000-8000-000000000002"),
            Some("node-gpu-01"),
            "tok1234567890abcdef",
            &["/bin/sh".into()],
            None,
            vec![
                ("FOO".into(), "bar".into()),
                ("KORE_BLOCK".into(), "spoofed".into()),
                ("OSC7577_TOKEN".into(), "spoofed".into()),
                ("KORE_OSC7577_TOKEN".into(), "spoofed".into()),
            ],
        );
        let map: HashMap<String, String> = env.into_iter().collect();
        assert_eq!(map.get("TERM_PROGRAM").map(String::as_str), Some("kore"));
        assert_eq!(
            map.get("TERM_PROGRAM_VERSION").map(String::as_str),
            Some(kore_proto::APP_VERSION)
        );
        assert_eq!(map.get("KORE_BLOCK").map(String::as_str), Some("block:abcd1234"));
        assert_eq!(
            map.get("KORE_WINDOW").map(String::as_str),
            Some("window:01900000-0000-7000-8000-000000000002")
        );
        assert_eq!(map.get("OSC7577_TOKEN").map(String::as_str), Some("tok1234567890abcdef"));
        assert_eq!(
            map.get("KORE_OSC7577_TOKEN").map(String::as_str),
            Some("tok1234567890abcdef")
        );
        assert_eq!(map.get("KORE_HOST").map(String::as_str), Some("node-gpu-01"));
        assert_eq!(map.get("KORE_SERVER").map(String::as_str), Some("http://198.51.100.5:8198"));
        assert_eq!(
            map.get("KORE_SESSION").map(String::as_str),
            Some("session:01900000-0000-7000-8000-000000000001")
        );
        assert_eq!(map.get("FOO").map(String::as_str), Some("bar"));

        // Remote home_node_id derives relay socket KORE_SERVER (never injects auth token).
        let remote_env: HashMap<String, String> = mgr
            .build_block_env(
                "block:abcd1234",
                "session:01900000-0000-7000-8000-000000000001",
                None,
                Some("hub-node-uuid"),
                "",
                &["/bin/sh".into()],
                None,
                Vec::new(),
            )
            .into_iter()
            .collect();
        assert_eq!(
            remote_env.get("KORE_SERVER").map(String::as_str),
            Some(format!("unix://{}/relay/hub-node-uuid.sock", dir.display()).as_str())
        );

        // Empty host_id preserves existing host_id
        mgr.set_server_env("http://127.0.0.1:8198".into(), String::new());
        let env2: HashMap<String, String> = mgr
            .build_block_env(
                "block:abcd1234",
                "session:01900000-0000-7000-8000-000000000001",
                None,
                None,
                "",
                &["/bin/sh".into()],
                None,
                Vec::new(),
            )
            .into_iter()
            .collect();
        assert_eq!(env2.get("KORE_HOST").map(String::as_str), Some("node-gpu-01"));
        assert_eq!(env2.get("KORE_SERVER").map(String::as_str), Some("http://127.0.0.1:8198"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_ephemeral_persists_and_cleans_checkpoints() {
        let (mgr, dir) = test_manager("ephemeral");
        let size = PaneSize::default();
        let mut vt = create_engine(size, DEFAULT_SCROLLBACK_LINES);
        vt.feed(b"hello checkpoint\r\n");
        let (tx, _) = broadcast::channel(16);
        let blk = ManagedBlock {
            info: BlockInfo {
                id: "block:ephem001".into(),
                name: "kore-ephem".into(),
                session_id: "session:ephem001".into(),
                host_id: "host-init".into(),
                cwd: "/tmp".into(),
                title: "kore-ephem".into(),
                custom_title: String::new(),
                title_source: String::new(),
                status: BlockStatus::Running,
                size,
                seq: 18,
                pid: Some(12345),
                fg_process: String::new(),
                fg_pid: None,
                exit_code: None,
                ephemeral: true,
                agent: None,
                created_at: 100,
                updated_at: 100,
            },
            command: vec!["/bin/sh".into()],
            sock_path: dir.join("s").join("ephem.sock"),
            vt,
            ring: ByteRing::new(DEFAULT_RING_BYTES),
            tx,
            input_tx: None,
            ctrl_tx: None,
            input_writing: Arc::new(AtomicBool::new(false)),
            lease: None,
            fg_pgid: 0,
            shim_mode_bits: 0,
            waking: false,
            last_output_at: None,
            last_fg_owner_at: None,
            cached_fg_owner: None,
            resume_token: String::new(),
            home_node_id: None,
            window_id: None,
            agent_profile: None,
            program_status: ProgramStatusState::default(),
            osc7577: Osc7577Scanner::new(String::new()),
            bell_scanner: BellScanner::default(),
            osc52: Osc52Scanner::default(),
            clipboard: ClipboardRing::default(),
            command_history: Osc133CommandTracker::default(),
        };
        mgr.blocks.lock().unwrap().insert("block:ephem001".into(), blk);
        assert!(mgr.store.load_all().is_empty());

        let promoted = mgr.set_ephemeral("kore-ephem", false).unwrap();
        assert!(!promoted.ephemeral);
        let loaded = mgr.store.load_all();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].0.id, "block:ephem001");

        let demoted = mgr.set_ephemeral("block:ephem001", true).unwrap();
        assert!(demoted.ephemeral);
        assert!(mgr.store.load_all().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
