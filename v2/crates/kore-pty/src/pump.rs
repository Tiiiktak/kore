//! Async shim IPC pump loop and dormant/exited block wake lifecycle.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use kore_proto::model::{BlockInfo, BlockStatus};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::terminal_event::{
    CommandHistoryContext, CommandTransition, ProcessOwner, ProgramStatusDelta,
    SemanticPromptKind, TerminalMetadataEvent,
};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::manager::{note_pty_bytes_in, PtyManager};
use crate::osc7577::read_process_owner;
use crate::shim::{
    encode_resize, probe_shim_meta, read_frame, spawn_shim, write_frame, ShimFrame, ShimStoredMeta,
    C2S_ACK_EXIT, C2S_ATTACH, C2S_DETACH, C2S_INPUT, C2S_KILL_AND_EXIT, C2S_RESIZE,
};
use crate::store::StoredBlockMeta;
use crate::types::{
    bound_meta_command, bound_meta_cwd, bound_meta_name, unix_now, unix_now_ms, BlockEvent,
    GlobalBlockEvent, SemanticEvent, ShimCtrl, ShimInput, DEFAULT_RING_BYTES, SHIM_INPUT_CHUNK,
    SHIM_INPUT_QUEUE_CAP,
};

/// Intermediate result of the locked first phase of [`PtyManager::handle_shim_data`].
struct DataFrameContext {
    seq: u64,
    bytes: Bytes,
    title_changed: bool,
    new_title: String,
    cwd_changed: bool,
    new_cwd: String,
    saw_bell: bool,
    vt_events: Vec<TerminalMetadataEvent>,
    /// `(selection, data, total, entry_id)` for OSC 52 clipboard copies.
    clipboard_writes: Vec<(String, String, u64, u64)>,
    /// `Some(owner_pid)` when the cached foreground owner must be refreshed by a
    /// blocking `/proc` probe performed outside the registry lock.
    owner_probe_request: Option<Option<u32>>,
    cached_owner: Option<ProcessOwner>,
    owner_probe_started_at: Option<Instant>,
}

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
                                note_pty_bytes_in(chunk.len() as u64);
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
                        if let Some(slot) = mgr.block_slot(&block_id) {
                            let mut blk = slot.lock();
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
                        if let Some((meta, snap)) = mgr.handle_shim_data(
                            &block_id,
                            end_seq,
                            bytes,
                            replay_done,
                            &read_process_owner,
                        ) {
                            mgr.save_checkpoint_pair(&meta, &snap);
                        }
                    }
                    Ok(Some(ShimFrame::Exited { exit_code, .. })) => {
                        clean_exit = true;
                        let mut global_events: Vec<GlobalBlockEvent> = Vec::new();
                        let exit_event = {
                            if let Some(slot) = mgr.block_slot(&block_id) {
                                let mut blk = slot.lock();
                                blk.info.status = BlockStatus::Exited;
                                blk.info.exit_code = Some(exit_code);
                                blk.info.updated_at = unix_now();
                                let removed = blk.program_status.clear_with_ids();
                                if !removed.is_empty() {
                                    global_events.push(GlobalBlockEvent::ProgramStatusRemoved {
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
                                global_events.push(GlobalBlockEvent::ChildExited {
                                    block_id: block_id.clone(),
                                    exit_code,
                                    error: None,
                                });
                                Some((
                                    blk.tx.clone(),
                                    BlockEvent::Exited {
                                        exit_code,
                                        seq: blk.info.seq,
                                    },
                                ))
                            } else {
                                None
                            }
                        };
                        let exited_block = exit_event.is_some();
                        for event in global_events {
                            let _ = mgr.global_tx.send(event);
                        }
                        if let Some((tx, event)) = exit_event {
                            let _ = tx.send(event);
                        }
                        if exited_block {
                            let _ = mgr.semantic_tx.send(SemanticEvent::BlockExited {
                                block_id: block_id.clone(),
                                exit_code: Some(exit_code),
                            });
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

    /// Process one `S2C_DATA` shim frame for `block_id`.
    ///
    /// Hot-path VT parsing, ring accounting, and scanner feeds run under that
    /// block's OWN state lock (never the registry lock); the blocking `/proc`
    /// foreground-owner probe is then run with no lock held at all so a slow
    /// probe on one block never stalls other blocks, and metadata/OSC 7577/
    /// program-status finalization re-takes only that block's lock briefly.
    /// Broadcast events are emitted only after unlocking.
    ///
    /// Returns an optional `(meta, snapshot)` checkpoint pair to persist off-lock.
    fn handle_shim_data(
        &self,
        block_id: &str,
        end_seq: u64,
        bytes: Bytes,
        replay_done: bool,
        owner_probe: &dyn Fn(u32) -> Option<ProcessOwner>,
    ) -> Option<(StoredBlockMeta, ViewportSnapshot)> {
        // Phase 1: in-memory VT/ring/scanner work under this block's state lock.
        let slot = self.block_slot(block_id)?;
        let ctx = {
            let mut blk = slot.lock();
            // Detect shim replay ring-wrap skip: if `end_seq` jumped ahead of
            // `blk.info.seq + bytes.len()`, bytes were lost in the shim ring, so
            // reset VT, realign the ring watermark, and notify attached WS clients
            // via `BlockEvent::SeqGap`.
            let chunk_len = bytes.len() as u64;
            if end_seq > 0 && end_seq > blk.info.seq.saturating_add(chunk_len) {
                let skipped_to = end_seq.saturating_sub(chunk_len);
                blk.vt.reset();
                blk.ring.set_watermark(skipped_to);
                blk.info.seq = skipped_to;
                let _ = blk.tx.send(BlockEvent::SeqGap { seq: skipped_to });
            }
            let prev_title = blk.vt.title().to_string();
            let prev_cwd = blk.vt.cwd().to_string();
            let saw_bell = blk.bell_scanner.feed(&bytes);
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
            // Drain VT metadata events first so we only read `/proc` when an
            // event actually needs `fg_owner` (title/pwd/OSC 7501/7577) or at
            // most once every 2 seconds.
            let vt_events = blk.vt.take_pending_events();
            let title_changed = new_title != prev_title;
            let cwd_changed = new_cwd != prev_cwd && !new_cwd.is_empty();
            let has_osc7501 = vt_events
                .iter()
                .any(|ev| matches!(ev, TerminalMetadataEvent::ProgramStatus(_)));
            let has_osc7577_marker = blk.osc7577.is_mid_sequence()
                || bytes.windows(6).any(|w| w == b"]7577;")
                || bytes.contains(&0x1b);
            let owner_pid = if blk.fg_pgid > 0 {
                Some(blk.fg_pgid)
            } else {
                blk.info.pid
            };
            let owner_pid_changed =
                blk.cached_fg_owner.as_ref().map(|o| o.pid) != owner_pid;
            let owner_stale = owner_pid_changed
                || blk
                    .last_fg_owner_at
                    .is_none_or(|t| now_inst.saturating_duration_since(t) >= Duration::from_secs(2));
            let need_owner = title_changed || cwd_changed || has_osc7501 || has_osc7577_marker;
            let (owner_probe_request, cached_owner, owner_probe_started_at) =
                if need_owner && (owner_stale || blk.cached_fg_owner.is_none()) {
                    (Some(owner_pid), None, Some(now_inst))
                } else if need_owner {
                    (None, blk.cached_fg_owner.clone(), None)
                } else {
                    (None, None, None)
                };
            let clipboard_writes = blk
                .osc52
                .feed(&bytes)
                .into_iter()
                .map(|(sel, data)| {
                    let total = data.len() as u64;
                    let entry = blk.clipboard.push(sel, data.clone());
                    (entry.selection, data, total, entry.id)
                })
                .collect();
            let _ = blk.tx.send(BlockEvent::Data {
                seq,
                bytes: bytes.clone(),
            });
            DataFrameContext {
                seq,
                bytes,
                title_changed,
                new_title,
                cwd_changed,
                new_cwd,
                saw_bell,
                vt_events,
                clipboard_writes,
                owner_probe_request,
                cached_owner,
                owner_probe_started_at,
            }
        };

        // Phase 2: blocking `/proc` owner probe with NO lock held.
        let probed_owner: Option<Option<ProcessOwner>> = ctx
            .owner_probe_request
            .map(|pid_opt| pid_opt.and_then(|pid| owner_probe(pid)));

        // Phase 3: apply owner-dependent metadata/OSC 7577/program status and
        // collect events; broadcast them after dropping the lock. The registry
        // is re-checked so a concurrently killed block drops this frame.
        let mut global_events: Vec<GlobalBlockEvent> = Vec::new();
        let mut semantic_events: Vec<SemanticEvent> = Vec::new();
        let (checkpoint, block_events, event_tx, semantic_events): (
            _,
            Vec<BlockEvent>,
            Option<broadcast::Sender<BlockEvent>>,
            Vec<SemanticEvent>,
        ) = {
            let slot = self.block_slot(block_id)?;
            let mut blk = slot.lock();
            let mut block_events: Vec<BlockEvent> = Vec::new();
            let fg_owner = match probed_owner {
                Some(owner) => {
                    blk.cached_fg_owner = owner.clone();
                    blk.last_fg_owner_at = ctx.owner_probe_started_at;
                    owner
                }
                None => ctx.cached_owner,
            };
            let block_id = block_id.to_string();
            let block_name = blk.info.name.clone();
            if ctx.title_changed {
                global_events.push(GlobalBlockEvent::TitleChanged {
                    block_id: block_id.clone(),
                    title: ctx.new_title,
                    owner: fg_owner.clone(),
                });
            }
            if ctx.cwd_changed {
                global_events.push(GlobalBlockEvent::PwdChanged {
                    block_id: block_id.clone(),
                    pwd: ctx.new_cwd,
                    owner: fg_owner.clone(),
                });
            }
            if ctx.saw_bell {
                global_events.push(GlobalBlockEvent::Bell {
                    block_id: block_id.clone(),
                });
            }
            for (sel, clip_data, total, id) in ctx.clipboard_writes {
                global_events.push(GlobalBlockEvent::ClipboardWritten {
                    block_id: block_id.clone(),
                    id,
                    selection: sel,
                    data: clip_data,
                    total,
                });
            }
            let mut cp_out = None;
            let block_pid = blk.info.pid;
            if blk
                .osc7577
                .feed_with_context(&ctx.bytes, block_pid, fg_owner.clone())
            {
                let summaries = blk.osc7577.records().iter().map(|r| r.summary()).collect();
                global_events.push(GlobalBlockEvent::ProgramResumeChanged {
                    block_id: block_id.clone(),
                    block_name: block_name.clone(),
                    records: summaries,
                });
                if !blk.info.ephemeral {
                    cp_out = Some(Self::build_checkpoint(&blk));
                }
            }
            for mut event in ctx.vt_events {
                match &mut event {
                    TerminalMetadataEvent::ProgramStatus(status) => {
                        status.record.seq = ctx.seq;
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
                                    global_events.push(
                                        GlobalBlockEvent::ProgramStatusRemoved {
                                            block_id: block_id.clone(),
                                            block_name: block_name.clone(),
                                            ids: evicted_ids,
                                            reason: "evicted",
                                            state: blk.program_status.clone(),
                                        },
                                    );
                                }
                                global_events.push(GlobalBlockEvent::ProgramStatusChanged {
                                    block_id: block_id.clone(),
                                    block_name: block_name.clone(),
                                    id,
                                    record,
                                    reason: "report",
                                    state: blk.program_status.clone(),
                                });
                            }
                            ProgramStatusDelta::Removed { ids, reason } => {
                                global_events.push(GlobalBlockEvent::ProgramStatusRemoved {
                                    block_id: block_id.clone(),
                                    block_name: block_name.clone(),
                                    ids,
                                    reason,
                                    state: blk.program_status.clone(),
                                });
                            }
                            ProgramStatusDelta::Unchanged => {}
                        }
                    }
                    TerminalMetadataEvent::SemanticPrompt(sp) => {
                        // Drive the shared OSC 133 command state machine from the
                        // VT engine's canonical semantic events (single parse path).
                        let cwd = blk.vt.cwd().to_string();
                        let history_ctx = CommandHistoryContext {
                            now_ms: unix_now_ms(),
                            seq: ctx.seq,
                            cwd: (!cwd.is_empty()).then_some(cwd.as_str()),
                        };
                        for transition in blk.command_history.apply_prompt(sp, &history_ctx) {
                            semantic_events.push(match transition {
                                CommandTransition::PromptReady => SemanticEvent::PromptReady {
                                    block_id: block_id.clone(),
                                },
                                CommandTransition::CommandStarted { index, command } => {
                                    SemanticEvent::CommandStarted {
                                        block_id: block_id.clone(),
                                        index,
                                        command,
                                    }
                                }
                                CommandTransition::CommandFinished { record } => {
                                    SemanticEvent::CommandFinished {
                                        block_id: block_id.clone(),
                                        record,
                                    }
                                }
                            });
                        }
                        global_events.push(GlobalBlockEvent::SemanticPrompt {
                            block_id: block_id.clone(),
                            event: sp.clone(),
                        });
                        if sp.kind == SemanticPromptKind::PromptStart
                            && !blk.program_status.records.is_empty()
                        {
                            let removed = blk.program_status.clear_working_on_prompt_ids();
                            if !removed.is_empty() {
                                global_events.push(GlobalBlockEvent::ProgramStatusRemoved {
                                    block_id: block_id.clone(),
                                    block_name: block_name.clone(),
                                    ids: removed,
                                    reason: "prompt",
                                    state: blk.program_status.clone(),
                                });
                            }
                        }
                    }
                    TerminalMetadataEvent::Notification(notif) => {
                        global_events.push(GlobalBlockEvent::Notification {
                            block_id: block_id.clone(),
                            block_name: block_name.clone(),
                            source: notif.source.clone(),
                            title: notif.title.clone(),
                            body: notif.body.clone(),
                        });
                    }
                    TerminalMetadataEvent::Progress(prog) => {
                        global_events.push(GlobalBlockEvent::ProgressReport {
                            block_id: block_id.clone(),
                            progress: prog.clone(),
                        });
                    }
                }
                block_events.push(BlockEvent::Metadata {
                    seq: ctx.seq,
                    event,
                });
            }
            (
                cp_out,
                block_events,
                Some(blk.tx.clone()),
                semantic_events,
            )
        };
        for event in global_events {
            let _ = self.global_tx.send(event);
        }
        for event in semantic_events {
            let _ = self.semantic_tx.send(event);
        }
        if let Some(tx) = event_tx {
            for event in block_events {
                let _ = tx.send(event);
            }
        }
        checkpoint
    }

    pub(crate) fn mark_unexpected_exit(&self, block_id: &str) {
        let mut global_events: Vec<GlobalBlockEvent> = Vec::new();
        let Some(slot) = self.block_slot(block_id) else {
            return;
        };
        let exit_event = {
            let mut blk = slot.lock();
            if blk.info.status != BlockStatus::Running {
                return;
            }
            blk.info.status = BlockStatus::Exited;
            blk.input_tx = None;
            blk.ctrl_tx = None;
            blk.info.updated_at = unix_now();
            let removed = blk.program_status.clear_with_ids();
            if !removed.is_empty() {
                global_events.push(GlobalBlockEvent::ProgramStatusRemoved {
                    block_id: block_id.to_string(),
                    block_name: blk.info.name.clone(),
                    ids: removed,
                    reason: "child_exited",
                    state: blk.program_status.clone(),
                });
            }
            global_events.push(GlobalBlockEvent::ChildExited {
                block_id: block_id.to_string(),
                exit_code: -1,
                error: Some("unexpected shim disconnect".into()),
            });
            Some((
                blk.tx.clone(),
                BlockEvent::Exited {
                    exit_code: -1,
                    seq: blk.info.seq,
                },
            ))
        };
        for event in global_events {
            let _ = self.global_tx.send(event);
        }
        if exit_event.is_some() {
            let _ = self.semantic_tx.send(SemanticEvent::BlockExited {
                block_id: block_id.to_string(),
                exit_code: None,
            });
        }
        if let Some((tx, event)) = exit_event {
            let _ = tx.send(event);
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
            let slot = self
                .block_slot(block_id)
                .ok_or_else(|| anyhow!("block not found: {block_id}"))?;
            let mut blk = slot.lock();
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
            if let Some(slot) = self.block_slot(block_id) {
                slot.lock().waking = false;
            }
            return Err(e);
        }

        let probe_res = probe_shim_meta(&sock_path).await;
        let (bin, _) = match probe_res {
            Ok(v) => v,
            Err(e) => {
                if let Some(slot) = self.block_slot(block_id) {
                    slot.lock().waking = false;
                }
                return Err(e);
            }
        };

        let (input_tx, input_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<ShimCtrl>();
        let input_writing = Arc::new(AtomicBool::new(false));
        let (info, checkpoint_to_save) = {
            let slot = self
                .block_slot(block_id)
                .ok_or_else(|| anyhow!("block vanished during wake: {block_id}"))?;
            let mut blk = slot.lock();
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
                Some(Self::build_checkpoint(&blk))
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc as std_mpsc;
    use std::sync::Arc;
    use std::time::Duration;

    use kore_proto::model::PaneSize;
    use kore_proto::terminal_event::ProgramStatusState;
    use kore_vt::create_engine;

    use super::*;
    use crate::osc7577::Osc7577Scanner;
    use crate::ring::ByteRing;
    use crate::types::{
        BellScanner, BlockSlot, ClipboardRing, ManagedBlock, Osc133CommandTracker, Osc52Scanner,
        ShimCtrl, ShimInput, DEFAULT_RING_BYTES, DEFAULT_SCROLLBACK_LINES, SHIM_INPUT_QUEUE_CAP,
    };

    fn test_block(id: &str, pid: u32) -> ManagedBlock {
        let size = PaneSize::default();
        let (tx, _) = broadcast::channel(64);
        let (ctrl_tx, _) = mpsc::unbounded_channel::<ShimCtrl>();
        ManagedBlock {
            info: BlockInfo {
                id: id.to_string(),
                name: format!("kore-{}", &id[id.len().saturating_sub(8)..]),
                session_id: "session:test".into(),
                host_id: "host-test".into(),
                cwd: "/tmp".into(),
                title: "test".into(),
                custom_title: String::new(),
                title_source: String::new(),
                status: BlockStatus::Running,
                size,
                seq: 0,
                pid: Some(pid),
                fg_process: String::new(),
                fg_pid: None,
                exit_code: None,
                ephemeral: false,
                agent: None,
                created_at: 1,
                updated_at: 1,
            },
            command: vec!["/bin/sh".into()],
            sock_path: PathBuf::from("/nonexistent"),
            vt: create_engine(size, DEFAULT_SCROLLBACK_LINES),
            ring: ByteRing::new(DEFAULT_RING_BYTES),
            tx,
            input_tx: None,
            ctrl_tx: Some(ctrl_tx),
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
        }
    }

    fn test_manager(tag: &str) -> (Arc<PtyManager>, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "kore-pty-pump-{tag}-{}-{}",
            std::process::id(),
            &Uuid::new_v4().simple().to_string()[..8]
        ));
        kore_proto::fs_sec::ensure_private_dir(&dir).unwrap();
        let mgr = PtyManager::with_shim_binary_for_test(
            "host-test".into(),
            dir.clone(),
            PathBuf::from("/bin/false"),
        )
        .unwrap();
        (Arc::new(mgr), dir)
    }

    /// A slow foreground-owner `/proc` probe for one block must not stall
    /// registry operations for other blocks (or metadata reads of that block),
    /// because the probe runs outside the registry lock.
    #[test]
    fn slow_owner_probe_on_one_block_does_not_block_other_blocks() {
        let (mgr, dir) = test_manager("isolation");
        let (slow_in_tx, _slow_in_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        let (fast_in_tx, _fast_in_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        {
            let mut slow = test_block("block:00000001", 4242);
            slow.input_tx = Some(slow_in_tx);
            let mut fast = test_block("block:00000002", 4243);
            fast.input_tx = Some(fast_in_tx);
            mgr.insert_block_slot("block:00000001".into(), BlockSlot::new(slow));
            mgr.insert_block_slot("block:00000002".into(), BlockSlot::new(fast));
        }
        let payload = Bytes::from_static(b"\x1b[31mhi");
        let payload_len = payload.len() as u64;

        let (entered_tx, entered_rx) = std_mpsc::channel::<()>();
        let (release_tx, release_rx) = std_mpsc::channel::<()>();
        let mgr_bg = Arc::clone(&mgr);
        let worker = std::thread::spawn(move || {
            let probe = move |pid: u32| -> Option<ProcessOwner> {
                assert_eq!(pid, 4242);
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
                None
            };
            mgr_bg.handle_shim_data("block:00000001", payload_len, payload, true, &probe)
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("block 1 owner probe should start");

        // While block 1 is parked inside its blocking probe (lock released),
        // operations on block 2 and metadata reads of block 1 must complete.
        let (done_tx, done_rx) = std_mpsc::channel();
        let mgr_fg = Arc::clone(&mgr);
        let fast = std::thread::spawn(move || {
            let fast_size = mgr_fg.terminal_size("block:00000002").unwrap();
            mgr_fg
                .write_input("block:00000002", Bytes::from_static(b"echo hi\n"))
                .unwrap();
            mgr_fg
                .set_block_title("block:00000002", "fast-title".into(), "test".into())
                .unwrap();
            let fast_title = mgr_fg.get_block("block:00000002").unwrap().title;
            let slow_size = mgr_fg.terminal_size("block:00000001").unwrap();
            let _ = done_tx.send((fast_size, fast_title, slow_size));
        });

        let result = done_rx.recv_timeout(Duration::from_secs(5));
        // Always unblock the parked probe before asserting so a failure cannot
        // leave the worker thread hanging.
        let _ = release_tx.send(());
        let _ = worker.join();
        let _ = fast.join();

        let (fast_size, fast_title, slow_size) = result
            .expect("operations on other blocks must not wait on a blocked block's I/O probe");
        assert_eq!(fast_size, PaneSize::default());
        assert_eq!(fast_title, "fast-title");
        assert_eq!(slow_size, PaneSize::default());

        // The blocked frame itself must still be applied once the probe returns.
        let slow = mgr.get_block("block:00000001").unwrap();
        assert_eq!(slow.seq, payload_len);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Per-block input backpressure and `pty_stats` counters stay isolated per
    /// block: one saturated block reports a full queue without affecting another.
    #[test]
    fn saturated_block_input_queue_does_not_block_other_blocks() {
        let (mgr, dir) = test_manager("input-iso");
        let (slow_tx, _slow_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        let (fast_tx, _fast_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        {
            let mut slow = test_block("block:0000000a", 5001);
            slow.input_tx = Some(slow_tx);
            let mut fast = test_block("block:0000000b", 5002);
            fast.input_tx = Some(fast_tx);
            mgr.insert_block_slot("block:0000000a".into(), BlockSlot::new(slow));
            mgr.insert_block_slot("block:0000000b".into(), BlockSlot::new(fast));
        }

        for i in 0..SHIM_INPUT_QUEUE_CAP {
            mgr.write_input("block:0000000a", Bytes::from(format!("chunk-{i}")))
                .expect("queue slot should be available");
        }
        let full = mgr.write_input("block:0000000a", Bytes::from_static(b"overflow"));
        assert!(
            full.as_ref()
                .is_err_and(|e| e.to_string().contains("queue full")),
            "expected full queue error, got {full:?}"
        );
        // Another block's input path is completely unaffected.
        mgr.write_input("block:0000000b", Bytes::from_static(b"ok"))
            .expect("other block input must still be accepted");

        // Feed output to block b only; its ring counter advances while a stays at 0.
        mgr.handle_shim_data(
            "block:0000000b",
            5,
            Bytes::from_static(b"hello"),
            true,
            &|_| panic!("owner probe must not run without a metadata trigger"),
        );

        let stats = mgr.pty_stats();
        assert_eq!(stats["blocks"], 2);
        assert_eq!(stats["running_blocks"], 2);
        assert_eq!(stats["active_blocks"], 1);
        assert_eq!(stats["bytes_out"], 5);
        assert!(stats["bytes_in"].is_u64());
        let per_block = stats["per_block"].as_array().unwrap();
        assert_eq!(per_block.len(), 2);
        let a = &per_block[0];
        let b = &per_block[1];
        assert_eq!(a["block_id"], "block:0000000a");
        assert_eq!(a["bytes_out"], 0);
        assert_eq!(a["input_queue_free"], 0);
        assert_eq!(a["active"], false);
        assert_eq!(b["block_id"], "block:0000000b");
        assert_eq!(b["bytes_out"], 5);
        assert_eq!(b["input_queue_free"], SHIM_INPUT_QUEUE_CAP - 1);
        assert_eq!(b["active"], true);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Per-block state isolation: while block A's own state lock is parked (as a
    /// long VT feed, capture, checkpoint build or scrollback compression would
    /// park it), every hot-path operation on block B — registry lookup,
    /// `terminal_size`, `write_input`, `set_block_title`, `capture` and B's own
    /// shim data pump — completes promptly, while an operation that genuinely
    /// needs A only resumes once A's lock is released. A registry-wide lock on
    /// the hot path would hang every one of the B assertions.
    #[test]
    fn parked_block_state_lock_does_not_stall_other_blocks() {
        let (mgr, dir) = test_manager("state-iso");
        let (a_in_tx, _a_in_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        let (b_in_tx, _b_in_rx) = mpsc::channel::<ShimInput>(SHIM_INPUT_QUEUE_CAP);
        {
            let mut a = test_block("block:00000031", 7001);
            a.input_tx = Some(a_in_tx);
            let mut b = test_block("block:00000032", 7002);
            b.input_tx = Some(b_in_tx);
            mgr.insert_block_slot("block:00000031".into(), BlockSlot::new(a));
            mgr.insert_block_slot("block:00000032".into(), BlockSlot::new(b));
        }

        // Park block A's state lock on this thread, exactly like a long VT feed.
        let slot_a = mgr
            .block_slot("block:00000031")
            .expect("block A must be registered");
        let parked = slot_a.lock();

        let (b_tx, b_rx) = std_mpsc::channel();
        let (a_tx, a_rx) = std_mpsc::channel();
        let mgr_bg = Arc::clone(&mgr);
        let worker = std::thread::spawn(move || {
            // Registry lookup of B never waits on A's state lock.
            let lookup_b = mgr_bg.block_slot("block:00000032").is_some();
            let size_b = mgr_bg.terminal_size("block:00000032");
            let wrote_b = mgr_bg.write_input("block:00000032", Bytes::from_static(b"echo b\n"));
            let title_b = mgr_bg.set_block_title("block:00000032", "b-title".into(), "test".into());
            let cap_b = mgr_bg.capture("block:00000032", 10, false, true);
            // The real hot path: B's shim data frame must be applied (VT feed,
            // ring accounting, Data event) while A is parked. The probe closure
            // panics if it is ever called, so this frame must stay probe-free.
            // (The return value is only a checkpoint pair, `None` here because
            // no OSC 7577 record changed; completion is proven by `fed_head`.)
            let _ = mgr_bg.handle_shim_data(
                "block:00000032",
                5,
                Bytes::from_static(b"hello"),
                true,
                &|_| panic!("no metadata trigger, owner probe must not run"),
            );
            let fed_head = mgr_bg
                .block_slot("block:00000032")
                .expect("block B must still be registered")
                .lock()
                .ring
                .head_seq();
            let _ = b_tx.send((
                lookup_b,
                size_b,
                wrote_b,
                title_b.map(|i| i.title),
                cap_b,
                fed_head,
            ));
            // An operation on A needs A's own lock, so it must stay parked.
            let _ = a_tx.send(mgr_bg.terminal_size("block:00000031"));
        });

        let (lookup_b, size_b, wrote_b, title_b, cap_b, fed_head) = b_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("operations on block B must not wait on block A's state lock");
        assert!(lookup_b, "registry lookup for B must succeed while A is parked");
        assert_eq!(size_b.unwrap(), PaneSize::default());
        assert!(wrote_b.is_ok(), "write_input on B must not block");
        assert_eq!(title_b.as_deref().ok(), Some("b-title"));
        assert!(cap_b.is_ok(), "capture on B must not block");
        assert_eq!(fed_head, 5, "B's shim data frame must apply while A is parked");

        // A's own operation is still blocked while A's guard is held, proving
        // the parked guard really covers block A (no phantom isolation).
        assert!(
            a_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "operations on block A must wait for A's own state lock"
        );

        drop(parked);
        let a = a_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("block A operation must resume once its state lock is released");
        assert!(a.is_ok());
        let _ = worker.join();
        let _ = std::fs::remove_dir_all(&dir);
    }


    #[test]
    fn osc133_semantic_events_and_command_history_flow_through_pump() {
        let (mgr, dir) = test_manager("osc133-events");
        mgr.insert_block_slot(
            "block:00000020".into(),
            BlockSlot::new(test_block("block:00000020", 6001)),
        );
        let mut rx = mgr.subscribe_semantic_events();

        let payload = Bytes::from_static(
            b"\x1b]7;file://host/work\x07\x1b]133;A\x07$ \x1b]133;B\x07echo hi\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07",
        );
        let len = payload.len() as u64;
        mgr.handle_shim_data("block:00000020", len, payload, true, &|_| None);

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        assert_eq!(events.len(), 3, "got {events:?}");
        assert!(matches!(
            &events[0],
            SemanticEvent::PromptReady { block_id } if block_id == "block:00000020"
        ));
        assert!(matches!(
            &events[1],
            SemanticEvent::CommandStarted { block_id, index: 0, command }
                if block_id == "block:00000020" && command == "echo hi"
        ));
        assert!(matches!(
            &events[2],
            SemanticEvent::CommandFinished { block_id, record }
                if block_id == "block:00000020"
                    && record.index == 0
                    && record.command == "echo hi"
                    && record.exit_code == Some(0)
                    && record.cwd.as_deref() == Some("/work")
                    && !record.running
        ));
        // Second command start then prompt finalizes the missing `D`.
        let payload2 = Bytes::from_static(
            b"\x1b]133;A\x07$ \x1b]133;B\x07sleep 1\x1b]133;C\x07",
        );
        let len2 = payload2.len() as u64;
        mgr.handle_shim_data("block:00000020", len2, payload2, true, &|_| None);

        let snap = mgr.command_history("block:00000020").unwrap();
        assert_eq!(snap.last_command.as_deref(), Some("echo hi"));
        assert_eq!(snap.running_command.as_deref(), Some("sleep 1"));
        assert_eq!(snap.commands.len(), 2);
        assert_eq!(snap.commands[0].command, "echo hi");
        assert_eq!(snap.commands[0].cwd.as_deref(), Some("/work"));
        assert!(snap.commands[0].duration_ms.is_some());
        assert_eq!(snap.commands[1].command, "sleep 1");
        assert!(snap.commands[1].running);
        assert_eq!(snap.commands[1].cwd.as_deref(), Some("/work"));
        assert!(snap.commands[1].untrusted);
        assert_eq!(snap.commands[1].trust, "untrusted_terminal_output");
        assert_eq!(snap.commands[1].source, "osc133");

        // Unexpected shim disconnect emits BlockExited with no exit code.
        mgr.mark_unexpected_exit("block:00000020");
        let mut exit_events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            exit_events.push(event);
        }
        assert!(exit_events.iter().any(|event| matches!(
            event,
            SemanticEvent::BlockExited { block_id, exit_code: None }
                if block_id == "block:00000020"
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn osc133_bracketed_paste_echo_does_not_duplicate_command_through_pump() {
        let (mgr, dir) = test_manager("osc133-paste");
        mgr.insert_block_slot(
            "block:00000021".into(),
            BlockSlot::new(test_block("block:00000021", 6002)),
        );
        let mut rx = mgr.subscribe_semantic_events();

        // Real bash 5.1 readline echo for `\x1b[200~echo hello-world\x1b[201~`
        // followed by Enter: paste echoed once, then readline redraws the line
        // after CR + prompt-width cursor-forward CSIs.
        let payload = Bytes::from_static(
            concat!(
                "\x1b]133;A\x07$ \x1b]133;B\x07",
                "\x1b[7mecho hello-world\x1b[27m",
                "\r\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C",
                "echo hello-world\r\n\x1b[?2004l\r\x1b]133;C\x07",
            )
            .as_bytes(),
        );
        let len = payload.len() as u64;
        mgr.handle_shim_data("block:00000021", len, payload, true, &|_| None);

        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            events.push(event);
        }
        assert!(
            events.iter().any(|event| matches!(
                event,
                SemanticEvent::CommandStarted { command, .. } if command == "echo hello-world"
            )),
            "got {events:?}"
        );
        let snap = mgr.command_history("block:00000021").unwrap();
        assert_eq!(snap.running_command.as_deref(), Some("echo hello-world"));
        assert_eq!(snap.commands.len(), 1);
        assert_eq!(snap.commands[0].command, "echo hello-world");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
