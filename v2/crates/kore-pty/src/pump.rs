//! Async shim IPC pump loop and dormant/exited block wake lifecycle.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use kore_proto::model::{BlockInfo, BlockStatus};
use kore_proto::terminal_event::{ProgramStatusDelta, SemanticPromptKind, TerminalMetadataEvent};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::manager::PtyManager;
use crate::osc7577::read_process_owner;
use crate::shim::{
    encode_resize, probe_shim_meta, read_frame, spawn_shim, write_frame, ShimFrame, ShimStoredMeta,
    C2S_ACK_EXIT, C2S_ATTACH, C2S_DETACH, C2S_INPUT, C2S_KILL_AND_EXIT, C2S_RESIZE,
};
use crate::types::{
    bound_meta_command, bound_meta_cwd, bound_meta_name, unix_now, BlockEvent, GlobalBlockEvent,
    ShimCtrl, ShimInput, DEFAULT_RING_BYTES, SHIM_INPUT_CHUNK, SHIM_INPUT_QUEUE_CAP,
};

impl PtyManager {
    pub(crate) fn spawn_shim_pump(
        self: &Arc<Self>,
        block_id: String,
        sock_path: PathBuf,
        since_seq: u64,
        mut input_rx: mpsc::Receiver<ShimInput>,
        mut ctrl_rx: mpsc::UnboundedReceiver<ShimCtrl>,
        input_writing: Arc<AtomicBool>,
    ) {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            let Ok(stream) = UnixStream::connect(&sock_path).await else {
                warn!(%block_id, "failed to connect to shim socket");
                mgr.mark_unexpected_exit(&block_id);
                return;
            };
            let (mut rd, mut wr) = stream.into_split();
            if let Err(e) = write_frame(&mut wr, C2S_ATTACH, &since_seq.to_le_bytes()).await {
                warn!(%block_id, error = %e, "failed to send C2S_ATTACH");
                mgr.mark_unexpected_exit(&block_id);
                return;
            }

            let writer_bid = block_id.clone();
            let detached = Arc::new(AtomicBool::new(false));
            let detached_wr = Arc::clone(&detached);
            let writing_flag = Arc::clone(&input_writing);
            let mut writer_task = tokio::spawn(async move {
                loop {
                    let res = tokio::select! {
                        biased;
                        ctrl = ctrl_rx.recv() => {
                            let Some(ctrl) = ctrl else { break };
                            match ctrl {
                                ShimCtrl::Resize(sz) => {
                                    write_frame(&mut wr, C2S_RESIZE, &encode_resize(sz)).await
                                }
                                ShimCtrl::KillAndExit(grace) => {
                                    write_frame(&mut wr, C2S_KILL_AND_EXIT, &grace.to_le_bytes()).await
                                }
                                ShimCtrl::AckExit => write_frame(&mut wr, C2S_ACK_EXIT, &[]).await,
                                ShimCtrl::Detach => {
                                    detached_wr.store(true, Ordering::Relaxed);
                                    let _ = write_frame(&mut wr, C2S_DETACH, &[]).await;
                                    break;
                                }
                            }
                        }
                        req = input_rx.recv() => {
                            let Some(req) = req else { break };
                            writing_flag.store(true, Ordering::Relaxed);
                            let mut r = Ok(());
                            for chunk in req.data.chunks(SHIM_INPUT_CHUNK) {
                                r = write_frame(&mut wr, C2S_INPUT, chunk).await;
                                if r.is_err() {
                                    break;
                                }
                            }
                            writing_flag.store(false, Ordering::Relaxed);
                            if r.is_ok() {
                                if let Some(done) = req.done {
                                    let _ = done.send(());
                                }
                            }
                            r
                        }
                    };
                    if let Err(e) = res {
                        writing_flag.store(false, Ordering::Relaxed);
                        debug!(block_id = %writer_bid, error = %e, "shim writer closed");
                        break;
                    }
                }
            });

            let mut clean_exit = false;
            let mut replay_done = false;
            loop {
                match read_frame(&mut rd).await {
                    Ok(Some(ShimFrame::AttachAck(bin))) => {
                        let mut map = mgr.blocks.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(blk) = map.get_mut(&block_id) {
                            blk.info.pid = if bin.child_pid > 0 {
                                Some(bin.child_pid)
                            } else {
                                None
                            };
                            blk.fg_pgid = bin.fg_pgid;
                            blk.shim_mode_bits = bin.mode_bits;
                            if bin.gap {
                                blk.vt.reset();
                                blk.ring.set_watermark(bin.base_seq);
                                blk.info.seq = bin.base_seq;
                                let _ = blk.tx.send(BlockEvent::SeqGap { seq: bin.base_seq });
                            }
                        }
                    }
                    Ok(Some(ShimFrame::Data { end_seq, bytes })) => {
                        let checkpoint_to_save = {
                            let mut map = mgr.blocks.lock().unwrap_or_else(|e| e.into_inner());
                            let mut cp_out = None;
                            if let Some(blk) = map.get_mut(&block_id) {
                                // Detect shim replay ring-wrap skip: if `end_seq` jumped
                                // ahead of `blk.info.seq + bytes.len()`, bytes were lost
                                // in the shim ring, so reset VT, realign the ring watermark,
                                // and notify attached WS clients via `BlockEvent::SeqGap`.
                                let chunk_len = bytes.len() as u64;
                                if end_seq > 0
                                    && end_seq > blk.info.seq.saturating_add(chunk_len)
                                {
                                    let skipped_to = end_seq.saturating_sub(chunk_len);
                                    blk.vt.reset();
                                    blk.ring.set_watermark(skipped_to);
                                    blk.info.seq = skipped_to;
                                    let _ = blk.tx.send(BlockEvent::SeqGap { seq: skipped_to });
                                }
                                let prev_title = blk.vt.title().to_string();
                                let prev_cwd = blk.vt.cwd().to_string();
                                let saw_bell = blk.bell_scanner.feed(&bytes);
                                blk.command_history.feed(&bytes);
                                blk.vt.feed(&bytes);
                                let seq = blk.ring.push(&bytes);
                                blk.info.seq = seq;
                                blk.info.updated_at = unix_now();
                                let now_inst = Instant::now();
                                blk.last_output_at = Some(now_inst);
                                let new_title = blk.vt.title().to_string();
                                let new_cwd = blk.vt.cwd().to_string();
                                if blk.info.custom_title.is_empty() && !new_title.is_empty() {
                                    blk.info.title = new_title.clone();
                                }
                                if !new_cwd.is_empty() {
                                    blk.info.cwd = new_cwd.clone();
                                }
                                // Drain synthetic VT replies. While replaying historical shim ring
                                // bytes before `ShimFrame::ReplayDone`, discard all replies so a
                                // daemon restart never types stale query responses into the live
                                // foreground process.
                                let replies = blk.vt.take_pending_replies();
                                if replay_done {
                                    let detached = blk.tx.receiver_count() == 0;
                                    for reply in replies {
                                        let is_osc7501_reply = reply.starts_with(b"\x1b]7501;");
                                        if is_osc7501_reply || detached {
                                            if let Some(tx) = &blk.input_tx {
                                                let _ = tx.try_send(ShimInput {
                                                    data: Bytes::from(reply),
                                                    done: None,
                                                });
                                            }
                                        }
                                    }
                                }
                                // Drain VT metadata events first so we only read `/proc`
                                // when an event actually needs `fg_owner` (title/pwd/OSC 7501/7577)
                                // or at most once every 2 seconds.
                                let vt_events = blk.vt.take_pending_events();
                                let title_changed = new_title != prev_title;
                                let cwd_changed = new_cwd != prev_cwd && !new_cwd.is_empty();
                                let has_osc7501 = vt_events.iter().any(|ev| {
                                    matches!(ev, TerminalMetadataEvent::ProgramStatus(_))
                                });
                                let has_osc7577_marker = blk.osc7577.is_mid_sequence()
                                    || bytes.windows(6).any(|w| w == b"]7577;")
                                    || bytes.contains(&0x1b);
                                let owner_pid = if blk.fg_pgid > 0 {
                                    Some(blk.fg_pgid)
                                } else {
                                    blk.info.pid
                                };
                                let owner_pid_changed = blk.cached_fg_owner.as_ref().map(|o| o.pid) != owner_pid;
                                let owner_stale = owner_pid_changed
                                    || blk
                                        .last_fg_owner_at
                                        .is_none_or(|t| now_inst.saturating_duration_since(t) >= Duration::from_secs(2));
                                let need_owner = title_changed
                                    || cwd_changed
                                    || has_osc7501
                                    || has_osc7577_marker;
                                let fg_owner = if need_owner && (owner_stale || blk.cached_fg_owner.is_none()) {
                                    let owner = owner_pid.and_then(read_process_owner);
                                    blk.cached_fg_owner = owner.clone();
                                    blk.last_fg_owner_at = Some(now_inst);
                                    owner
                                } else if need_owner {
                                    blk.cached_fg_owner.clone()
                                } else {
                                    None
                                };
                                if title_changed {
                                    let _ = mgr.global_tx.send(GlobalBlockEvent::TitleChanged {
                                        block_id: block_id.clone(),
                                        title: new_title,
                                        owner: fg_owner.clone(),
                                    });
                                }
                                if cwd_changed {
                                    let _ = mgr.global_tx.send(GlobalBlockEvent::PwdChanged {
                                        block_id: block_id.clone(),
                                        pwd: new_cwd,
                                        owner: fg_owner.clone(),
                                    });
                                }
                                if saw_bell {
                                    let _ = mgr.global_tx.send(GlobalBlockEvent::Bell {
                                        block_id: block_id.clone(),
                                    });
                                }
                                for (sel, clip_data) in blk.osc52.feed(&bytes) {
                                    let total = clip_data.len() as u64;
                                    let entry = blk.clipboard.push(sel.clone(), clip_data.clone());
                                    let _ = mgr.global_tx.send(GlobalBlockEvent::ClipboardWritten {
                                        block_id: block_id.clone(),
                                        id: entry.id,
                                        selection: sel,
                                        data: clip_data,
                                        total,
                                    });
                                }
                                if blk.osc7577.feed_with_context(
                                    &bytes,
                                    blk.info.pid,
                                    fg_owner.clone(),
                                ) {
                                    let summaries = blk
                                        .osc7577
                                        .records()
                                        .iter()
                                        .map(|r| r.summary())
                                        .collect();
                                    let _ = mgr.global_tx.send(GlobalBlockEvent::ProgramResumeChanged {
                                        block_id: block_id.clone(),
                                        block_name: blk.info.name.clone(),
                                        records: summaries,
                                    });
                                    if !blk.info.ephemeral {
                                        cp_out = Some(Self::build_checkpoint(blk));
                                    }
                                }
                                let _ = blk.tx.send(BlockEvent::Data { seq, bytes });
                                for mut event in vt_events {
                                    match &mut event {
                                        TerminalMetadataEvent::ProgramStatus(status) => {
                                            status.record.seq = seq;
                                            let delta = blk
                                                .program_status
                                                .apply_with_owner(status, fg_owner.clone());
                                            match delta {
                                                ProgramStatusDelta::Changed {
                                                    id,
                                                    record,
                                                    evicted_ids,
                                                } => {
                                                    if !evicted_ids.is_empty() {
                                                        let _ = mgr.global_tx.send(
                                                            GlobalBlockEvent::ProgramStatusRemoved {
                                                                block_id: block_id.clone(),
                                                                block_name: blk.info.name.clone(),
                                                                ids: evicted_ids,
                                                                reason: "evicted",
                                                                state: blk.program_status.clone(),
                                                            },
                                                        );
                                                    }
                                                    let _ = mgr.global_tx.send(
                                                        GlobalBlockEvent::ProgramStatusChanged {
                                                            block_id: block_id.clone(),
                                                            block_name: blk.info.name.clone(),
                                                            id,
                                                            record,
                                                            reason: "report",
                                                            state: blk.program_status.clone(),
                                                        },
                                                    );
                                                }
                                                ProgramStatusDelta::Removed { ids, reason } => {
                                                    let _ = mgr.global_tx.send(
                                                        GlobalBlockEvent::ProgramStatusRemoved {
                                                            block_id: block_id.clone(),
                                                            block_name: blk.info.name.clone(),
                                                            ids,
                                                            reason,
                                                            state: blk.program_status.clone(),
                                                        },
                                                    );
                                                }
                                                ProgramStatusDelta::Unchanged => {}
                                            }
                                        }
                                        TerminalMetadataEvent::SemanticPrompt(sp) => {
                                            let _ = mgr.global_tx.send(GlobalBlockEvent::SemanticPrompt {
                                                block_id: block_id.clone(),
                                                event: sp.clone(),
                                            });
                                            if sp.kind == SemanticPromptKind::PromptStart
                                                && !blk.program_status.records.is_empty()
                                            {
                                                let removed =
                                                    blk.program_status.clear_working_on_prompt_ids();
                                                if !removed.is_empty() {
                                                    let _ = mgr.global_tx.send(
                                                        GlobalBlockEvent::ProgramStatusRemoved {
                                                            block_id: block_id.clone(),
                                                            block_name: blk.info.name.clone(),
                                                            ids: removed,
                                                            reason: "prompt",
                                                            state: blk.program_status.clone(),
                                                        },
                                                    );
                                                }
                                            }
                                        }
                                        TerminalMetadataEvent::Notification(notif) => {
                                            let _ = mgr.global_tx.send(GlobalBlockEvent::Notification {
                                                block_id: block_id.clone(),
                                                block_name: blk.info.name.clone(),
                                                source: notif.source.clone(),
                                                title: notif.title.clone(),
                                                body: notif.body.clone(),
                                            });
                                        }
                                        TerminalMetadataEvent::Progress(prog) => {
                                            let _ = mgr.global_tx.send(GlobalBlockEvent::ProgressReport {
                                                block_id: block_id.clone(),
                                                progress: prog.clone(),
                                            });
                                        }
                                    }
                                    let _ = blk.tx.send(BlockEvent::Metadata { seq, event });
                                }
                            }
                            cp_out
                        };
                        if let Some((meta, snap)) = checkpoint_to_save {
                            mgr.save_checkpoint_pair(&meta, &snap);
                        }
                    }
                    Ok(Some(ShimFrame::Exited { exit_code, .. })) => {
                        clean_exit = true;
                        {
                            let mut map = mgr.blocks.lock().unwrap_or_else(|e| e.into_inner());
                            if let Some(blk) = map.get_mut(&block_id) {
                                blk.info.status = BlockStatus::Exited;
                                blk.info.exit_code = Some(exit_code);
                                blk.info.updated_at = unix_now();
                                let removed = blk.program_status.clear_with_ids();
                                if !removed.is_empty() {
                                    let _ = mgr.global_tx.send(GlobalBlockEvent::ProgramStatusRemoved {
                                        block_id: block_id.clone(),
                                        block_name: blk.info.name.clone(),
                                        ids: removed,
                                        reason: "child_exited",
                                        state: blk.program_status.clone(),
                                    });
                                }
                                blk.input_tx = None;
                                if let Some(tx) = blk.ctrl_tx.take() {
                                    let _ = tx.send(ShimCtrl::AckExit);
                                }
                                let _ = mgr.global_tx.send(GlobalBlockEvent::ChildExited {
                                    block_id: block_id.clone(),
                                    exit_code,
                                    error: None,
                                });
                                let _ = blk.tx.send(BlockEvent::Exited {
                                    exit_code,
                                    seq: blk.info.seq,
                                });
                            }
                        }
                        // Cleanly exited blocks must not resurrect as Dormant on the next daemon boot.
                        mgr.store.remove(&block_id);
                        mgr.store.remove_rekey_aliases_for(&block_id);
                        break;
                    }
                    Ok(Some(ShimFrame::ReplayDone { .. })) => {
                        replay_done = true;
                    }
                    Ok(Some(ShimFrame::Meta { .. })) => {}
                    Ok(Some(ShimFrame::Error(msg))) => {
                        warn!(%block_id, error = %msg, "shim error frame");
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            if !clean_exit && !detached.load(Ordering::Relaxed) {
                mgr.mark_unexpected_exit(&block_id);
            }
            // Wait briefly so writer_task flushes C2S_ACK_EXIT cleanly, then abort so
            // any pending input oneshots fail promptly rather than hanging.
            if tokio::time::timeout(Duration::from_millis(200), &mut writer_task)
                .await
                .is_err()
            {
                writer_task.abort();
            }
        });
    }

    pub(crate) fn mark_unexpected_exit(&self, block_id: &str) {
        let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(blk) = map.get_mut(block_id) {
            if blk.info.status == BlockStatus::Running {
                blk.info.status = BlockStatus::Exited;
                blk.input_tx = None;
                blk.ctrl_tx = None;
                blk.info.updated_at = unix_now();
                let removed = blk.program_status.clear_with_ids();
                if !removed.is_empty() {
                    let _ = self.global_tx.send(GlobalBlockEvent::ProgramStatusRemoved {
                        block_id: block_id.to_string(),
                        block_name: blk.info.name.clone(),
                        ids: removed,
                        reason: "child_exited",
                        state: blk.program_status.clone(),
                    });
                }
                let _ = self.global_tx.send(GlobalBlockEvent::ChildExited {
                    block_id: block_id.to_string(),
                    exit_code: -1,
                    error: Some("unexpected shim disconnect".into()),
                });
                let _ = blk.tx.send(BlockEvent::Exited {
                    exit_code: -1,
                    seq: blk.info.seq,
                });
            }
        }
    }

    pub async fn wake_block(self: &Arc<Self>, block_id: &str) -> Result<BlockInfo> {
        let (
            name,
            session_id,
            window_id,
            agent_profile,
            home_node_id,
            cwd,
            command,
            resume_env,
            size,
            sock_path,
            created_at,
            ephemeral,
            new_token,
        ) = {
            let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            let blk = map
                .get_mut(block_id)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            if blk.info.status == BlockStatus::Running {
                return Ok(blk.info.clone());
            }
            if blk.waking {
                bail!("block {block_id} is already waking");
            }
            blk.waking = true;
            let chosen = blk.osc7577.chosen_trusted().cloned();
            let wake_cmd = chosen
                .as_ref()
                .filter(|r| !r.command.is_empty())
                .map(|r| r.command.clone())
                .unwrap_or_else(|| blk.command.clone());
            let wake_cwd = chosen
                .as_ref()
                .filter(|r| !r.cwd.is_empty() && std::path::Path::new(&r.cwd).is_dir())
                .map(|r| r.cwd.clone())
                .unwrap_or_else(|| blk.info.cwd.clone());
            let wake_env: Vec<(String, String)> = chosen
                .map(|r| r.env.into_iter().collect())
                .unwrap_or_default();
            let new_token = Uuid::new_v4().simple().to_string();
            blk.resume_token = new_token.clone();
            blk.osc7577.set_token(new_token.clone());
            (
                blk.info.name.clone(),
                blk.info.session_id.clone(),
                blk.window_id.clone(),
                blk.agent_profile.clone(),
                blk.home_node_id.clone(),
                wake_cwd,
                wake_cmd,
                wake_env,
                blk.info.size,
                blk.sock_path.clone(),
                blk.info.created_at,
                blk.info.ephemeral,
                new_token,
            )
        };

        let meta = ShimStoredMeta {
            id: block_id.to_string(),
            name: bound_meta_name(&name),
            session_id: session_id.clone(),
            cwd: bound_meta_cwd(&cwd),
            command: bound_meta_command(&command),
            provider: "shell".into(),
            created_at,
            home_node_id: home_node_id.clone(),
            ephemeral,
        };
        let env_vars = self.build_block_env(
            block_id,
            &session_id,
            window_id.as_deref(),
            home_node_id.as_deref(),
            &new_token,
            &command,
            agent_profile.as_deref(),
            resume_env,
        );

        let spawn_res = spawn_shim(
            &self.shim_bin,
            &sock_path,
            &cwd,
            size,
            DEFAULT_RING_BYTES,
            &meta,
            &command,
            &env_vars,
        )
        .await;
        if let Err(e) = spawn_res {
            if let Some(blk) = self
                .blocks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(block_id)
            {
                blk.waking = false;
            }
            return Err(e);
        }

        let probe_res = probe_shim_meta(&sock_path).await;
        let (bin, _) = match probe_res {
            Ok(v) => v,
            Err(e) => {
                if let Some(blk) = self
                    .blocks
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(block_id)
                {
                    blk.waking = false;
                }
                return Err(e);
            }
        };

        let (input_tx, input_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<ShimCtrl>();
        let input_writing = Arc::new(AtomicBool::new(false));
        let (info, checkpoint_to_save) = {
            let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            let blk = map
                .get_mut(block_id)
                .ok_or_else(|| anyhow!("block vanished during wake: {block_id}"))?;
            blk.waking = false;
            blk.input_tx = Some(input_tx);
            blk.ctrl_tx = Some(ctrl_tx);
            blk.input_writing = Arc::clone(&input_writing);
            blk.fg_pgid = bin.fg_pgid;
            blk.shim_mode_bits = bin.mode_bits;
            blk.cached_fg_owner = None;
            blk.last_fg_owner_at = None;
            // Reset stale alt-screen / modes cleanly and align ring watermark to fresh shim seq=0
            blk.vt.feed(b"\x1b[?1049l\x1b[0m\x1b[?25h\x1b[?2004l\x1b[?1l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[r\r\n");
            let _ = blk.vt.take_pending_replies();
            blk.ring.set_watermark(0);
            blk.info.status = BlockStatus::Running;
            blk.info.pid = if bin.child_pid > 0 {
                Some(bin.child_pid)
            } else {
                None
            };
            blk.info.exit_code = None;
            blk.info.seq = 0;
            blk.info.updated_at = unix_now();
            let info = blk.info.clone();
            let cp = if !blk.info.ephemeral {
                Some(Self::build_checkpoint(blk))
            } else {
                None
            };
            let _ = blk.tx.send(BlockEvent::Woken {
                block: Box::new(info.clone()),
            });
            (info, cp)
        };
        if let Some((meta, snap)) = checkpoint_to_save {
            self.save_checkpoint_pair(&meta, &snap);
        }
        self.spawn_shim_pump(
            block_id.to_string(),
            sock_path,
            0,
            input_rx,
            ctrl_rx,
            input_writing,
        );
        Ok(info)
    }
}
