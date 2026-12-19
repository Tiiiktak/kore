//! Async shim IPC pump loop and dormant/exited block wake lifecycle.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use kore_proto::model::{BlockInfo, BlockStatus};
use kore_proto::terminal_event::TerminalMetadataEvent;
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::manager::PtyManager;
use crate::shim::{
    encode_resize, probe_shim_meta, read_frame, spawn_shim, write_frame, ShimFrame, ShimStoredMeta,
    C2S_ACK_EXIT, C2S_ATTACH, C2S_INPUT, C2S_KILL_AND_EXIT, C2S_RESIZE,
};
use crate::types::{
    bound_meta_command, unix_now, BlockEvent, ShimCtrl, ShimInput, DEFAULT_RING_BYTES,
    SHIM_INPUT_CHUNK, SHIM_INPUT_QUEUE_CAP,
};

impl PtyManager {
    pub(crate) fn spawn_shim_pump(
        self: &Arc<Self>,
        block_id: String,
        sock_path: PathBuf,
        since_seq: u64,
        mut input_rx: mpsc::Receiver<ShimInput>,
        mut ctrl_rx: mpsc::UnboundedReceiver<ShimCtrl>,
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
                            }
                        }
                        req = input_rx.recv() => {
                            let Some(req) = req else { break };
                            let mut r = Ok(());
                            for chunk in req.data.chunks(SHIM_INPUT_CHUNK) {
                                r = write_frame(&mut wr, C2S_INPUT, chunk).await;
                                if r.is_err() {
                                    break;
                                }
                            }
                            if r.is_ok() {
                                if let Some(done) = req.done {
                                    let _ = done.send(());
                                }
                            }
                            r
                        }
                    };
                    if let Err(e) = res {
                        debug!(block_id = %writer_bid, error = %e, "shim writer closed");
                        break;
                    }
                }
            });

            let mut clean_exit = false;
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
                            }
                        }
                    }
                    Ok(Some(ShimFrame::Data { bytes, .. })) => {
                        let mut map = mgr.blocks.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(blk) = map.get_mut(&block_id) {
                            blk.vt.feed(&bytes);
                            let seq = blk.ring.push(&bytes);
                            blk.info.seq = seq;
                            blk.info.updated_at = unix_now();
                            blk.last_output_at = Some(Instant::now());
                            if blk.info.custom_title.is_empty() {
                                let t = blk.vt.title();
                                if !t.is_empty() {
                                    blk.info.title = t.to_string();
                                }
                            }
                            let c = blk.vt.cwd();
                            if !c.is_empty() {
                                blk.info.cwd = c.to_string();
                            }
                            // Always drain synthetic DA1/DSR replies, but ONLY forward when detached
                            // (prevents double reply injecting garbage keystrokes when xterm.js is attached!)
                            let replies = blk.vt.take_pending_replies();
                            if blk.tx.receiver_count() == 0 {
                                for reply in replies {
                                    if let Some(tx) = &blk.input_tx {
                                        let _ = tx.try_send(ShimInput {
                                            data: Bytes::from(reply),
                                            done: None,
                                        });
                                    }
                                }
                            }
                            let _ = blk.tx.send(BlockEvent::Data { seq, bytes });
                            for mut event in blk.vt.take_pending_events() {
                                if let TerminalMetadataEvent::ProgramStatus(status) = &mut event {
                                    status.record.seq = seq;
                                }
                                let _ = blk.tx.send(BlockEvent::Metadata { seq, event });
                            }
                        }
                    }
                    Ok(Some(ShimFrame::Exited { exit_code, .. })) => {
                        clean_exit = true;
                        let mut map = mgr.blocks.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(blk) = map.get_mut(&block_id) {
                            blk.info.status = BlockStatus::Exited;
                            blk.info.exit_code = Some(exit_code);
                            blk.info.updated_at = unix_now();
                            blk.input_tx = None;
                            if let Some(tx) = blk.ctrl_tx.take() {
                                let _ = tx.send(ShimCtrl::AckExit);
                            }
                            let _ = blk.tx.send(BlockEvent::Exited {
                                exit_code,
                                seq: blk.info.seq,
                            });
                        }
                        break;
                    }
                    Ok(Some(ShimFrame::ReplayDone { .. })) | Ok(Some(ShimFrame::Meta { .. })) => {}
                    Ok(Some(ShimFrame::Error(msg))) => {
                        warn!(%block_id, error = %msg, "shim error frame");
                    }
                    Ok(None) | Err(_) => break,
                }
            }
            if !clean_exit {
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
                let _ = blk.tx.send(BlockEvent::Exited {
                    exit_code: -1,
                    seq: blk.info.seq,
                });
            }
        }
    }

    pub async fn wake_block(self: &Arc<Self>, block_id: &str) -> Result<BlockInfo> {
        let (name, session_id, cwd, command, size, sock_path, created_at) = {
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
            (
                blk.info.name.clone(),
                blk.info.session_id.clone(),
                blk.info.cwd.clone(),
                blk.command.clone(),
                blk.info.size,
                blk.sock_path.clone(),
                blk.info.created_at,
            )
        };

        let meta = ShimStoredMeta {
            id: block_id.to_string(),
            name: name.clone(),
            session_id,
            cwd: cwd.clone(),
            command: bound_meta_command(&command),
            provider: "shell".into(),
            created_at,
        };
        let env_vars = self.build_block_env(block_id, &name, Vec::new());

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
        let info = {
            let mut map = self.blocks.lock().unwrap_or_else(|e| e.into_inner());
            let blk = map
                .get_mut(block_id)
                .ok_or_else(|| anyhow!("block vanished during wake: {block_id}"))?;
            blk.waking = false;
            blk.input_tx = Some(input_tx);
            blk.ctrl_tx = Some(ctrl_tx);
            blk.fg_pgid = bin.fg_pgid;
            blk.shim_mode_bits = bin.mode_bits;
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
            let _ = blk.tx.send(BlockEvent::Woken {
                block: Box::new(info.clone()),
            });
            info
        };
        self.spawn_shim_pump(block_id.to_string(), sock_path, 0, input_rx, ctrl_rx);
        Ok(info)
    }
}
