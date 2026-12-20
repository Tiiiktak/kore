//! Background WS v2 event pumps: local PTY broadcast pump, initial attach payload
//! emitter (`KORESNP1` / delta resume / lazy scrollback), and cluster/broadcast pusher.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use kore_proto::terminal_event::{ProgramStatusEvent, TermEventPayload, TerminalMetadataEvent};
use kore_pty::BlockEvent;
use serde_json::json;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use crate::api::cluster::build_cluster_roster_json;
use crate::server::DaemonState;
use crate::ws::outbox::{CoalesceKey, OutboxTier, PriorityOutbox, WsFrame};
use crate::ws::{
    pack_frame, BroadcastEvent, FTYPE_TERM_DATA, FTYPE_TERM_EVENT, FTYPE_TERM_RESIZE,
    FTYPE_TERM_RESUME_ACK, FTYPE_TERM_SCROLLBACK, FTYPE_TERM_VIEWPORT,
};

pub(crate) fn spawn_broadcast_pusher(
    st: DaemonState,
    outbox: PriorityOutbox,
    roster_sub: Arc<AtomicBool>,
    events_sub: Arc<AtomicBool>,
) -> JoinHandle<()> {
    let mut roster_rx = st.roster_tx.subscribe();
    let mut bcast_rx = st.broadcast_tx.subscribe();
    tokio::spawn(async move {
        let mut periodic = tokio::time::interval(Duration::from_secs(5));
        periodic.tick().await;
        loop {
            tokio::select! {
                ev = bcast_rx.recv() => {
                    match ev {
                        Ok(BroadcastEvent::UiPrompt(v)) | Ok(BroadcastEvent::OpenUrl(v)) => {
                            if !outbox.send_json(OutboxTier::Critical, &v) && outbox.is_closed() {
                                break;
                            }
                        }
                        Ok(BroadcastEvent::LayoutSync(v)) => {
                            if !outbox.send_json(OutboxTier::Background, &v) && outbox.is_closed() {
                                break;
                            }
                        }
                        Ok(BroadcastEvent::LayoutTree(v)) => {
                            if !outbox.send_json(OutboxTier::Background, &v) && outbox.is_closed() {
                                break;
                            }
                        }
                        Ok(BroadcastEvent::UndoClose(v)) | Ok(BroadcastEvent::Activity(v)) => {
                            if (roster_sub.load(Ordering::Relaxed) || events_sub.load(Ordering::Relaxed))
                                && !outbox.send_json(OutboxTier::Background, &v)
                                && outbox.is_closed()
                            {
                                break;
                            }
                        }
                        Ok(BroadcastEvent::BlockLifecycle(v)) => {
                            if events_sub.load(Ordering::Relaxed)
                                && !outbox.send_json(OutboxTier::Background, &v)
                                && outbox.is_closed()
                            {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {}
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                res = roster_rx.recv() => {
                    if matches!(res, Err(broadcast::error::RecvError::Closed)) {
                        break;
                    }
                    if roster_sub.load(Ordering::Relaxed) || events_sub.load(Ordering::Relaxed) {
                        let data = build_cluster_roster_json(&st).await;
                        if !outbox.send_json(OutboxTier::Background, &json!({ "t": "roster", "data": data }))
                            && outbox.is_closed()
                        {
                            break;
                        }
                    }
                }
                _ = periodic.tick() => {
                    if roster_sub.load(Ordering::Relaxed) {
                        let data = build_cluster_roster_json(&st).await;
                        if !outbox.send_json(OutboxTier::Background, &json!({ "t": "roster", "data": data }))
                            && outbox.is_closed()
                        {
                            break;
                        }
                    }
                }
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn emit_attach_payload(
    st: &DaemonState,
    id: Option<&str>,
    block_id: &str,
    sub_id: u16,
    want_scrollback: bool,
    force_overflow_gap: bool,
    attach: &kore_pty::BlockAttach,
    outbox: &PriorityOutbox,
) -> u64 {
    let mut batch: Vec<WsFrame> = Vec::with_capacity(4);
    if let Some(sub_key) = id {
        if let Ok(geom) = serde_json::to_string(&json!({
            "t": "geom",
            "id": sub_key,
            "cols": attach.block.size.cols,
            "rows": attach.block.size.rows,
        })) {
            batch.push(WsFrame::Text(geom));
        }
    }
    if let Some((seq, ref delta)) = attach.resume_delta {
        let ack = serde_json::to_vec(&json!({
            "resumed": true,
            "cols": attach.block.size.cols,
            "rows": attach.block.size.rows,
            "delta_bytes": delta.len(),
        }))
        .unwrap_or_default();
        // The binary frame header is the single source of truth for the resume
        // watermark (`seq`); `delta_bytes` tells clients whether a `TERM_DATA`
        // frame at the same `seq` immediately follows.
        // Plain delta resume: append in strict FIFO order WITHOUT purging
        // previously queued `Discardable` frames (e.g. unsent `TERM_DATA` up to
        // `last_sent_seq` when `term_resume` was called with `since_seq == 0`).
        // If `send_sub_batch` hits overflow on this sub, fall back immediately
        // to an explicit `seq_gap(outbox_overflow)` + fresh `TERM_VIEWPORT`.
        batch.push(WsFrame::Binary(pack_frame(FTYPE_TERM_RESUME_ACK, sub_id, seq, &ack)));
        if !delta.is_empty() {
            batch.push(WsFrame::Binary(pack_frame(FTYPE_TERM_DATA, sub_id, seq, delta)));
        }
        if outbox.send_sub_batch(sub_id, batch) {
            return seq;
        }
        if !outbox.is_closed() {
            if let Ok(full) = st.pty.attach(block_id, 0) {
                if let Some(vp) = full.viewport {
                    let mut resync = Vec::with_capacity(2);
                    let ev = serde_json::to_vec(&json!({
                        "type": "seq_gap",
                        "seq": vp.seq,
                        "reason": "outbox_overflow",
                    }))
                    .unwrap_or_default();
                    resync.push(WsFrame::Binary(pack_frame(
                        FTYPE_TERM_EVENT,
                        sub_id,
                        vp.seq,
                        &ev,
                    )));
                    if let Ok(snap_bytes) = vp.to_bytes(true) {
                        resync.push(WsFrame::Binary(pack_frame(
                            FTYPE_TERM_VIEWPORT,
                            sub_id,
                            vp.seq,
                            &snap_bytes,
                        )));
                    }
                    outbox.send_resync_frames(sub_id, resync);
                    emit_fresh_program_status(&st.pty, block_id, sub_id, outbox);
                    return vp.seq;
                }
            }
        }
        return seq;
    }
    if let Some(ref vp) = attach.viewport {
        if force_overflow_gap || attach.had_gap {
            let reason = if force_overflow_gap {
                "outbox_overflow"
            } else {
                "since_seq_unavailable"
            };
            let ev = serde_json::to_vec(&json!({
                "type": "seq_gap",
                "seq": vp.seq,
                "reason": reason,
            }))
            .unwrap_or_default();
            batch.push(WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, sub_id, vp.seq, &ev)));
        }
        if let Ok(snap_bytes) = vp.to_bytes(true) {
            batch.push(WsFrame::Binary(pack_frame(
                FTYPE_TERM_VIEWPORT,
                sub_id,
                vp.seq,
                &snap_bytes,
            )));
        }
        outbox.send_resync_frames(sub_id, batch);
        if force_overflow_gap {
            emit_fresh_program_status(&st.pty, block_id, sub_id, outbox);
        }
        if want_scrollback && vp.scrollback_lines > 0 {
            if let Ok(chunk) =
                st.pty
                    .scrollback_slice(block_id, None, 200, Some(vp.scrollback_epoch))
            {
                if let Ok(pl) = serde_json::to_vec(&chunk) {
                    outbox.send_binary(
                        OutboxTier::Bulk,
                        pack_frame(FTYPE_TERM_SCROLLBACK, sub_id, vp.seq, &pl),
                    );
                }
            }
        }
        return vp.seq;
    }
    if !batch.is_empty() {
        outbox.send_resync_frames(sub_id, batch);
    }
    attach.block.seq
}

/// Re-emit the authoritative OSC 7501 `program_status` snapshot for `block_id`
/// after an overflow resync: always leads with a root `clear("")` so removed
/// records are wiped on the client, then re-emits all live records atomically.
fn emit_fresh_program_status(
    pty: &kore_pty::PtyManager,
    block_id: &str,
    sub_id: u16,
    outbox: &PriorityOutbox,
) {
    let Some(ps) = pty.program_status(block_id) else {
        return;
    };
    let now = crate::share_store::unix_now();
    let mut frames: Vec<(Option<CoalesceKey>, WsFrame)> =
        Vec::with_capacity(ps.records.len().saturating_add(1));
    if let Ok(clear_payload) = serde_json::to_vec(&TermEventPayload::Metadata {
        event: TerminalMetadataEvent::ProgramStatus(ProgramStatusEvent::clear("", now)),
        block_id: block_id.to_string(),
        at: now,
        seq: 0,
    }) {
        frames.push((
            Some(CoalesceKey::ProgramStatusClear),
            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, sub_id, 0, &clear_payload)),
        ));
    }
    for rec in ps.records {
        let key = CoalesceKey::ProgramStatus(rec.id.clone());
        let at = if rec.updated_at > 0 {
            rec.updated_at
        } else {
            now
        };
        let seq = rec.seq;
        if let Ok(payload) = serde_json::to_vec(&TermEventPayload::Metadata {
            event: TerminalMetadataEvent::ProgramStatus(ProgramStatusEvent { record: rec }),
            block_id: block_id.to_string(),
            at,
            seq,
        }) {
            frames.push((
                Some(key),
                WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, sub_id, seq, &payload)),
            ));
        }
    }
    outbox.replace_sub_program_status(sub_id, frames);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_local_pump(
    st: &DaemonState,
    id: String,
    sub_id: u16,
    block_id: String,
    mut rx: broadcast::Receiver<BlockEvent>,
    paused: Arc<AtomicBool>,
    last_sent_seq: Arc<AtomicU64>,
    outbox: PriorityOutbox,
) -> JoinHandle<()> {
    let pty = Arc::clone(&st.pty);
    tokio::spawn(async move {
        // Track the watermark of the most recent snapshot/attach so queued
        // broadcast `Data`/`Metadata` frames with `seq <= resync_floor_seq`
        // are skipped after an overflow or Lagged resync (zero dup TERM_DATA).
        let mut resync_floor_seq = last_sent_seq.load(Ordering::Relaxed);
        loop {
            let is_paused = paused.load(Ordering::Relaxed);
            tokio::select! {
                needs_resync = outbox.wait_resync(sub_id), if !is_paused => {
                    if !needs_resync {
                        break;
                    }
                    if !paused.load(Ordering::Relaxed) {
                        if let Ok(att) = pty.attach(&block_id, 0) {
                            if let Some(vp) = att.viewport {
                                resync_floor_seq = vp.seq;
                                last_sent_seq.store(vp.seq, Ordering::Relaxed);
                                let mut frames = Vec::with_capacity(2);
                                let ev = serde_json::to_vec(&json!({
                                    "type": "seq_gap",
                                    "seq": vp.seq,
                                    "reason": "outbox_overflow",
                                }))
                                .unwrap_or_default();
                                frames.push(WsFrame::Binary(pack_frame(
                                    FTYPE_TERM_EVENT,
                                    sub_id,
                                    vp.seq,
                                    &ev,
                                )));
                                if let Ok(snap) = vp.to_bytes(true) {
                                    frames.push(WsFrame::Binary(pack_frame(
                                        FTYPE_TERM_VIEWPORT,
                                        sub_id,
                                        vp.seq,
                                        &snap,
                                    )));
                                }
                                if !outbox.send_resync_frames(sub_id, frames) && outbox.is_closed() {
                                    break;
                                }
                                emit_fresh_program_status(&pty, &block_id, sub_id, &outbox);
                            }
                        } else {
                            // Block no longer exists; stop the pump cleanly rather than spinning.
                            break;
                        }
                    }
                }
                msg = rx.recv() => match msg {
                    Ok(BlockEvent::Data { seq, bytes }) => {
                        if paused.load(Ordering::Relaxed) || seq <= resync_floor_seq {
                            continue;
                        }
                        if outbox.send_binary_sub(sub_id, pack_frame(FTYPE_TERM_DATA, sub_id, seq, &bytes)) {
                            last_sent_seq.store(seq, Ordering::Relaxed);
                        } else if outbox.is_closed() {
                            break;
                        }
                    }
                    Ok(BlockEvent::Metadata { seq, mut event }) => {
                        if paused.load(Ordering::Relaxed) {
                            continue;
                        }
                        let coalesce = match &event {
                            TerminalMetadataEvent::ProgramStatus(st) => {
                                if st.record.state == "clear" {
                                    Some(CoalesceKey::ProgramStatusClear)
                                } else {
                                    Some(CoalesceKey::ProgramStatus(st.record.id.clone()))
                                }
                            }
                            TerminalMetadataEvent::Progress(_) => Some(CoalesceKey::Progress),
                            _ => None,
                        };
                        let at = match &mut event {
                            TerminalMetadataEvent::ProgramStatus(st) => {
                                if st.record.updated_at == 0 {
                                    st.record.updated_at = crate::share_store::unix_now();
                                }
                                st.record.updated_at
                            }
                            _ => crate::share_store::unix_now(),
                        };
                        let payload = match serde_json::to_vec(&TermEventPayload::Metadata {
                            event,
                            block_id: block_id.clone(),
                            at,
                            seq,
                        }) {
                            Ok(payload) => payload,
                            Err(_) => continue,
                        };
                        if !outbox.send_sub_lifecycle(
                            sub_id,
                            coalesce,
                            false,
                            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, sub_id, seq, &payload)),
                        ) && outbox.is_closed()
                        {
                            break;
                        }
                    }
                    Ok(BlockEvent::Resized { size }) => {
                        if let Ok(pl) = serde_json::to_vec(&size) {
                            outbox.send_sub_lifecycle(
                                sub_id,
                                Some(CoalesceKey::TermResize),
                                false,
                                WsFrame::Binary(pack_frame(FTYPE_TERM_RESIZE, sub_id, 0, &pl)),
                            );
                        }
                        let ev = serde_json::to_vec(&json!({
                            "type": "resize",
                            "cols": size.cols,
                            "rows": size.rows,
                        }))
                        .unwrap_or_default();
                        outbox.send_sub_lifecycle(
                            sub_id,
                            Some(CoalesceKey::ResizeEvent),
                            false,
                            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, sub_id, 0, &ev)),
                        );
                        if let Ok(geom) = serde_json::to_string(&json!({
                            "t": "geom",
                            "id": id,
                            "cols": size.cols,
                            "rows": size.rows,
                        })) {
                            if !outbox.send_sub_lifecycle(
                                sub_id,
                                Some(CoalesceKey::Geom),
                                false,
                                WsFrame::Text(geom),
                            ) && outbox.is_closed()
                            {
                                break;
                            }
                        }
                    }
                    Ok(BlockEvent::Exited { exit_code, seq }) => {
                        let ev = serde_json::to_vec(&json!({
                            "type": "child_exited",
                            "exit_code": exit_code,
                        }))
                        .unwrap_or_default();
                        outbox.send_sub_lifecycle(
                            sub_id,
                            None,
                            true,
                            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, sub_id, seq, &ev)),
                        );
                    }
                    Ok(BlockEvent::Woken { .. }) => {
                        let ev =
                            serde_json::to_vec(&json!({ "type": "session_woken" })).unwrap_or_default();
                        outbox.send_sub_lifecycle(
                            sub_id,
                            None,
                            true,
                            WsFrame::Binary(pack_frame(FTYPE_TERM_EVENT, sub_id, 0, &ev)),
                        );
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !paused.load(Ordering::Relaxed) {
                            if let Ok(att) = pty.attach(&block_id, 0) {
                                if let Some(vp) = att.viewport {
                                    resync_floor_seq = vp.seq;
                                    last_sent_seq.store(vp.seq, Ordering::Relaxed);
                                    let mut frames = Vec::with_capacity(2);
                                    let ev = serde_json::to_vec(
                                        &json!({ "type": "seq_gap", "seq": vp.seq, "reason": "lagged" }),
                                    )
                                    .unwrap_or_default();
                                    frames.push(WsFrame::Binary(pack_frame(
                                        FTYPE_TERM_EVENT,
                                        sub_id,
                                        vp.seq,
                                        &ev,
                                    )));
                                    if let Ok(snap) = vp.to_bytes(true) {
                                        frames.push(WsFrame::Binary(pack_frame(
                                            FTYPE_TERM_VIEWPORT,
                                            sub_id,
                                            vp.seq,
                                            &snap,
                                        )));
                                    }
                                    outbox.send_resync_frames(sub_id, frames);
                                    emit_fresh_program_status(&pty, &block_id, sub_id, &outbox);
                                }
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    })
}
