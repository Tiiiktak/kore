//! Unified Kore v2 WebSocket Multiplexer session driver (`/ws` & `kore-relay` tunnels).
//!
//! Speaks native `KORESNP1` (`0x02`), 12-byte `!BBHQ` binary frames (`0x01`–`0x09`),
//! JSON control frames, 4-tier priority outbox (`focus` -> Tier 1), lazy scrollback
//! pagination (Tier 3), and zero-copy multi-host remote bridging.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use kore_proto::model::PaneSize;
use kore_proto::wire::{ResizeLeaseAction, ScrollbackChunk, ScrollbackRequest};
use kore_proto::APP_VERSION;
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::api::cluster::build_cluster_roster_json;
use crate::server::DaemonState;
use crate::ws::dedup::{sanitize_client_id, ReserveVerdict};
use crate::ws::outbox::{OutboxTier, PriorityOutbox, WsFrame};
use crate::ws::pump::{emit_attach_payload, spawn_broadcast_pusher, spawn_local_pump};
use crate::ws::remote_bridge::RemoteBridge;
use crate::ws::{
    pack_frame, tier_for_sub, unpack_frame, BroadcastEvent, FTYPE_PING_PONG, FTYPE_TERM_INPUT,
    FTYPE_TERM_RESIZE, FTYPE_TERM_SCROLLBACK, FTYPE_TERM_SCROLLBACK_REQ,
};

/// Bounded per-subscription FIFO input queue (>= Apple client's 256 non-bulk window
/// and Tier-0's 256 ACK cap) plus an 8 MiB byte budget so memory stays bounded even
/// under large frames.
const LOCAL_SUB_INPUT_CAP: usize = 256;
const LOCAL_SUB_INPUT_MAX_BYTES: usize = 8 * 1024 * 1024;

struct LocalInputItem {
    client_seq: u64,
    bytes: Bytes,
}

enum SubBackend {
    Local {
        block_id: String,
        paused: Arc<AtomicBool>,
        last_sent_seq: Arc<AtomicU64>,
        task: JoinHandle<()>,
        input_tx: Option<mpsc::Sender<LocalInputItem>>,
        input_queued_bytes: Arc<AtomicUsize>,
        input_closed: Arc<AtomicBool>,
        input_cancel: Arc<Notify>,
        input_task: JoinHandle<()>,
    },
    Remote(RemoteBridge),
}

struct SubEntry {
    sub_id: u16,
    backend: SubBackend,
}

impl SubEntry {
    async fn shutdown(&mut self) {
        match &mut self.backend {
            SubBackend::Local {
                task,
                input_tx,
                input_closed,
                input_cancel,
                input_task,
                ..
            } => {
                task.abort();
                input_closed.store(true, Ordering::Relaxed);
                input_tx.take();
                input_cancel.notify_one();
                let _ = tokio::time::timeout(std::time::Duration::from_millis(200), input_task).await;
            }
            SubBackend::Remote(bridge) => bridge.shutdown().await,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_local_input_task(
    st: DaemonState,
    client_id: String,
    sub_key: String,
    sub_id: u16,
    block_id: String,
    outbox: PriorityOutbox,
    mut rx: mpsc::Receiver<LocalInputItem>,
    queued_bytes: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    cancel: Arc<Notify>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let release_bytes = |qb: &AtomicUsize, n: usize| {
            let _ = qb.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(n))
            });
        };
        let rollback_remaining = |st: &DaemonState,
                                  client_id: &str,
                                  block_id: &str,
                                  rx: &mut mpsc::Receiver<LocalInputItem>,
                                  qb: &AtomicUsize| {
            let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
            while let Ok(rem) = rx.try_recv() {
                release_bytes(qb, rem.bytes.len());
                dedup.rollback(client_id, block_id, rem.client_seq);
            }
        };

        while let Some(item) = rx.recv().await {
            let item_len = item.bytes.len();
            if closed.load(Ordering::Relaxed) {
                release_bytes(&queued_bytes, item_len);
                st.input_dedup
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .rollback(&client_id, &block_id, item.client_seq);
                rollback_remaining(&st, &client_id, &block_id, &mut rx, &queued_bytes);
                break;
            }

            // Phase 1 (cancel-safe): acquire permit & enqueue into shim writer channel.
            // If cancelled BEFORE enqueue succeeds, zero bytes reached the shim writer,
            // so roll back this seq AND all queued seqs behind it cleanly.
            let enq_res = tokio::select! {
                res = st.pty.enqueue_input(&block_id, item.bytes) => Some(res),
                _ = cancel.notified() => None,
            };
            release_bytes(&queued_bytes, item_len);
            let pending = match enq_res {
                None => {
                    st.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rollback(&client_id, &block_id, item.client_seq);
                    rollback_remaining(&st, &client_id, &block_id, &mut rx, &queued_bytes);
                    break;
                }
                Some(Ok(p)) => p,
                Some(Err(e)) => {
                    st.input_dedup
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rollback(&client_id, &block_id, item.client_seq);
                    outbox.send_json(
                        OutboxTier::Critical,
                        &json!({
                            "t": "term_input_ack",
                            "id": sub_key,
                            "sub_id": sub_id,
                            "client_seq": item.client_seq,
                            "ok": false,
                            "deduped": false,
                            "error": e.to_string(),
                        }),
                    );
                    continue;
                }
            };

            // Phase 2 (bytes already enqueued in shim writer): wait for shim socket
            // acceptance, then commit (or rollback on shim failure). If the WS session
            // cancels during Phase 2, move `wait_fut` into a tiny finisher so `client_seq`
            // still transitions accurately from `in_flight` to `committed` or rolled back,
            // while rolling back all unstarted items behind it immediately.
            let mut wait_fut = Box::pin(pending.wait());
            let wait_res = tokio::select! {
                res = &mut wait_fut => Some(res),
                _ = cancel.notified() => None,
            };
            let Some(res) = wait_res else {
                let st_fin = st.clone();
                let cid_fin = client_id.clone();
                let bid_fin = block_id.clone();
                let seq_fin = item.client_seq;
                tokio::spawn(async move {
                    let ok = wait_fut.await.is_ok();
                    let mut dedup = st_fin.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
                    if ok {
                        dedup.commit(&cid_fin, &bid_fin, seq_fin);
                    } else {
                        dedup.rollback(&cid_fin, &bid_fin, seq_fin);
                    }
                });
                rollback_remaining(&st, &client_id, &block_id, &mut rx, &queued_bytes);
                break;
            };
            {
                let mut dedup = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
                if res.is_ok() {
                    dedup.commit(&client_id, &block_id, item.client_seq);
                } else {
                    dedup.rollback(&client_id, &block_id, item.client_seq);
                }
            }
            let mut ack = json!({
                "t": "term_input_ack",
                "id": sub_key,
                "sub_id": sub_id,
                "client_seq": item.client_seq,
                "ok": res.is_ok(),
                "deduped": false,
            });
            if let Err(e) = res {
                ack["error"] = json!(e.to_string());
            }
            outbox.send_json(OutboxTier::Critical, &ack);
        }
    })
}

struct SessionCtx {
    st: DaemonState,
    /// Identity bound once by the first valid `hello`. Input dedup for this
    /// connection must never be rebound by a later `hello`, otherwise a
    /// reconnecting client could bypass its `(client_id, block_id)` dedup window.
    bound_client_id: String,
    hello_bound: bool,
    outbox: PriorityOutbox,
    focused: Arc<AtomicU16>,
    roster_sub: Arc<AtomicBool>,
    events_sub: Arc<AtomicBool>,
    subs_by_id: HashMap<String, SubEntry>,
    num_to_id: HashMap<u16, String>,
    owned_blocks: HashSet<String>,
    next_auto_sub: u16,
}

/// Drive one unified WS v2 multiplexed session until `inbound_rx` closes.
pub async fn run_ws_session(
    st: DaemonState,
    mut inbound_rx: mpsc::UnboundedReceiver<WsFrame>,
    outbox: PriorityOutbox,
) {
    let client_id = format!("ws_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let focused = Arc::new(AtomicU16::new(0));
    let roster_sub = Arc::new(AtomicBool::new(false));
    let events_sub = Arc::new(AtomicBool::new(false));

    outbox.send_json(
        OutboxTier::Critical,
        &json!({
            "t": "hello",
            "version": APP_VERSION,
            "host_id": st.host_id,
            "node_ip": st.self_ip,
            "proto": 2,
            "client_id": client_id,
            "dedup_client_id": client_id,
            "boot_id": st.boot_id,
        }),
    );

    let bg_task = spawn_broadcast_pusher(
        st.clone(),
        outbox.clone(),
        Arc::clone(&roster_sub),
        Arc::clone(&events_sub),
    );

    let mut ctx = SessionCtx {
        st,
        bound_client_id: client_id,
        hello_bound: false,
        outbox,
        focused,
        roster_sub,
        events_sub,
        subs_by_id: HashMap::new(),
        num_to_id: HashMap::new(),
        owned_blocks: HashSet::new(),
        next_auto_sub: 1,
    };

    while let Some(frame) = inbound_rx.recv().await {
        match frame {
            WsFrame::Binary(raw) => ctx.handle_binary(&raw),
            WsFrame::Text(txt) => ctx.handle_text(txt).await,
        }
    }

    bg_task.abort();
    ctx.cleanup().await;
    ctx.outbox.close();
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn recv_text(rx: &mut crate::ws::outbox::OutboxReceiver) -> Value {
        loop {
            match rx.recv().await.expect("outbox closed") {
                WsFrame::Text(text) => return serde_json::from_str(&text).unwrap(),
                WsFrame::Binary(_) => continue,
            }
        }
    }

    #[tokio::test]
    async fn duplicate_hello_cannot_rebind_existing_session_identity() {
        let rdir = std::env::temp_dir().join(format!(
            "kore-ws-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
        // Session hello handling does not spawn PTYs; a bogus shim path avoids
        // compiling the Linux-only shim just to exercise pure WS control state.
        let pty = std::sync::Arc::new(kore_pty::PtyManager::with_shim_binary_for_test(
            "host".into(),
            rdir.clone(),
            std::path::PathBuf::from("/bin/false"),
        ).unwrap());
        let st = DaemonState::new(
            "host".into(),
            "host".into(),
            "test-host".into(),
            "127.0.0.1".into(),
            0,
            "token".into(),
            None,
            None,
            pty,
            &rdir,
        );
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel();
        let (outbox, mut out_rx) = PriorityOutbox::new();
        let task = tokio::spawn(run_ws_session(st, in_rx, outbox));

        let initial = recv_text(&mut out_rx).await;
        let ephemeral = initial["client_id"].as_str().unwrap().to_string();
        assert!(ephemeral.starts_with("ws_"));

        in_tx.send(WsFrame::Text(json!({ "t": "hello", "client_id": "first-client" }).to_string())).unwrap();
        let first = recv_text(&mut out_rx).await;
        assert_eq!(first["client_id"], "first-client");
        assert_eq!(first["dedup_client_id"], "first-client");

        in_tx.send(WsFrame::Text(json!({ "t": "hello", "client_id": "attacker" }).to_string())).unwrap();
        let duplicate = recv_text(&mut out_rx).await;
        assert_eq!(duplicate["client_id"], "first-client");
        assert_eq!(duplicate["dedup_client_id"], "first-client");

        drop(in_tx);
        task.await.unwrap();
        let _ = std::fs::remove_dir_all(&rdir);
    }

    #[tokio::test]
    async fn hello_without_client_id_keeps_ephemeral_identity() {
        let rdir = std::env::temp_dir().join(format!(
            "kore-ws-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
        let pty = std::sync::Arc::new(kore_pty::PtyManager::with_shim_binary_for_test(
            "host".into(),
            rdir.clone(),
            std::path::PathBuf::from("/bin/false"),
        ).unwrap());
        let st = DaemonState::new(
            "host".into(),
            "host".into(),
            "test-host".into(),
            "127.0.0.1".into(),
            0,
            "token".into(),
            None,
            None,
            pty,
            &rdir,
        );
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel();
        let (outbox, mut out_rx) = PriorityOutbox::new();
        let task = tokio::spawn(run_ws_session(st, in_rx, outbox));

        let initial = recv_text(&mut out_rx).await;
        let ephemeral = initial["client_id"].as_str().unwrap().to_string();
        assert!(ephemeral.starts_with("ws_"));

        in_tx.send(WsFrame::Text(json!({ "t": "hello" }).to_string())).unwrap();
        let reply = recv_text(&mut out_rx).await;
        assert_eq!(reply["client_id"], ephemeral);
        assert_eq!(reply["dedup_client_id"], ephemeral);

        drop(in_tx);
        task.await.unwrap();
        let _ = std::fs::remove_dir_all(&rdir);
    }

    #[tokio::test]
    async fn hello_rejects_unsupported_protocol_version_without_binding_identity() {
        let rdir = std::env::temp_dir().join(format!(
            "kore-ws-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
        let pty = std::sync::Arc::new(kore_pty::PtyManager::with_shim_binary_for_test(
            "host".into(),
            rdir.clone(),
            std::path::PathBuf::from("/bin/false"),
        ).unwrap());
        let st = DaemonState::new(
            "host".into(),
            "host".into(),
            "test-host".into(),
            "127.0.0.1".into(),
            0,
            "token".into(),
            None,
            None,
            pty,
            &rdir,
        );
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel();
        let (outbox, mut out_rx) = PriorityOutbox::new();
        let task = tokio::spawn(run_ws_session(st, in_rx, outbox));

        let initial = recv_text(&mut out_rx).await;
        let ephemeral = initial["client_id"].as_str().unwrap().to_string();

        in_tx.send(WsFrame::Text(json!({
            "t": "hello",
            "client_id": "legacy-client",
            "protocol_version": 1,
        }).to_string())).unwrap();
        let err = recv_text(&mut out_rx).await;
        assert_eq!(err["t"], "err");
        assert!(err["error"].as_str().unwrap().contains("unsupported protocol_version"));

        // A rejected hello must not bind the connection's identity. A subsequent
        // v2 hello can still bind a fresh stable client id.
        in_tx.send(WsFrame::Text(json!({
            "t": "hello",
            "client_id": "v2-client",
            "protocol_version": 2,
        }).to_string())).unwrap();
        let hello = recv_text(&mut out_rx).await;
        assert_eq!(hello["t"], "hello");
        assert_eq!(hello["client_id"], "v2-client");
        assert_eq!(hello["dedup_client_id"], "v2-client");
        assert_ne!(hello["client_id"], ephemeral);

        drop(in_tx);
        task.await.unwrap();
        let _ = std::fs::remove_dir_all(&rdir);
    }

    #[tokio::test]
    async fn empty_hello_probe_does_not_block_initial_identity_bind() {
        let rdir = std::env::temp_dir().join(format!(
            "kore-ws-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
        let pty = std::sync::Arc::new(kore_pty::PtyManager::with_shim_binary_for_test(
            "host".into(),
            rdir.clone(),
            std::path::PathBuf::from("/bin/false"),
        ).unwrap());
        let st = DaemonState::new(
            "host".into(),
            "host".into(),
            "test-host".into(),
            "127.0.0.1".into(),
            0,
            "token".into(),
            None,
            None,
            pty,
            &rdir,
        );
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel();
        let (outbox, mut out_rx) = PriorityOutbox::new();
        let task = tokio::spawn(run_ws_session(st, in_rx, outbox));

        let initial = recv_text(&mut out_rx).await;
        let ephemeral = initial["client_id"].as_str().unwrap().to_string();

        // Bare hello probe before binding must echo ephemeral ID without locking out bind.
        in_tx.send(WsFrame::Text(json!({ "t": "hello" }).to_string())).unwrap();
        let probe = recv_text(&mut out_rx).await;
        assert_eq!(probe["client_id"], ephemeral);

        // First hello with client_id still binds cleanly.
        in_tx.send(WsFrame::Text(json!({ "t": "hello", "client_id": "mac-client-1" }).to_string())).unwrap();
        let bound = recv_text(&mut out_rx).await;
        assert_eq!(bound["client_id"], "mac-client-1");
        assert_eq!(bound["dedup_client_id"], "mac-client-1");

        // Subsequent hello with another client_id must be ignored.
        in_tx.send(WsFrame::Text(json!({ "t": "hello", "client_id": "attacker" }).to_string())).unwrap();
        let dup = recv_text(&mut out_rx).await;
        assert_eq!(dup["client_id"], "mac-client-1");
        assert_eq!(dup["dedup_client_id"], "mac-client-1");

        drop(in_tx);
        task.await.unwrap();
        let _ = std::fs::remove_dir_all(&rdir);
    }

    #[tokio::test]
    async fn layout_only_sub_with_magic_name_returns_tree_without_error() {
        let rdir = std::env::temp_dir().join(format!(
            "kore-ws-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        kore_proto::fs_sec::ensure_private_dir(&rdir).unwrap();
        let pty = std::sync::Arc::new(kore_pty::PtyManager::with_shim_binary_for_test(
            "host".into(),
            rdir.clone(),
            std::path::PathBuf::from("/bin/false"),
        ).unwrap());
        let st = DaemonState::new(
            "host".into(),
            "host".into(),
            "test-host".into(),
            "127.0.0.1".into(),
            0,
            "token".into(),
            None,
            None,
            pty,
            &rdir,
        );
        let (in_tx, in_rx) = tokio::sync::mpsc::unbounded_channel();
        let (outbox, mut out_rx) = PriorityOutbox::new();
        let task = tokio::spawn(run_ws_session(st, in_rx, outbox));

        let _initial = recv_text(&mut out_rx).await;

        in_tx.send(WsFrame::Text(json!({
            "t": "sub",
            "id": "layout-sub",
            "sub_id": 1,
            "name": "__layout__",
        }).to_string())).unwrap();
        let msg = recv_text(&mut out_rx).await;
        assert_eq!(msg["t"], "layout_tree");

        // Send a ping right after; if `sub __layout__` had emitted an `err`, we'd see `err` before `pong`.
        in_tx.send(WsFrame::Text(json!({ "t": "ping", "ts": 123 }).to_string())).unwrap();
        let pong = recv_text(&mut out_rx).await;
        assert_eq!(pong["t"], "pong");

        // Invalid client_id must return an explicit `err` rather than silently falling back.
        in_tx.send(WsFrame::Text(json!({ "t": "hello", "client_id": "bad id!" }).to_string())).unwrap();
        let bad_cid = recv_text(&mut out_rx).await;
        assert_eq!(bad_cid["t"], "err");
        assert!(bad_cid["error"].as_str().unwrap().contains("invalid client_id"));

        // Remote layout_only subscription must return explicit `err` instead of leaking a bridge.
        in_tx.send(WsFrame::Text(json!({
            "t": "sub",
            "id": "remote-layout",
            "node_ip": "198.51.100.99",
            "block_id": "__layout__",
        }).to_string())).unwrap();
        let rem_err = recv_text(&mut out_rx).await;
        assert_eq!(rem_err["t"], "err");
        assert!(rem_err["error"].as_str().unwrap().contains("remote layout_only"));

        drop(in_tx);
        task.await.unwrap();
        let _ = std::fs::remove_dir_all(&rdir);
    }
}

impl SessionCtx {
    async fn cleanup(&mut self) {
        let mut entries: Vec<SubEntry> = self.subs_by_id.drain().map(|(_, entry)| entry).collect();
        for entry in &mut entries {
            entry.shutdown().await;
            if let SubBackend::Local { block_id, .. } = &entry.backend {
                let _ = self.st.pty.own_block(block_id, &self.bound_client_id, ResizeLeaseAction::Disown, None);
            }
        }
        for bid in self.owned_blocks.drain() {
            let _ = self.st.pty.own_block(&bid, &self.bound_client_id, ResizeLeaseAction::Disown, None);
        }
    }

    fn alloc_sub_id(&mut self, requested: u16) -> u16 {
        if requested > 0 {
            return requested;
        }
        loop {
            let cand = self.next_auto_sub;
            self.next_auto_sub = self.next_auto_sub.wrapping_add(1).max(1);
            if !self.num_to_id.contains_key(&cand) {
                return cand;
            }
        }
    }

    fn resolve_sub_key(&self, v: &Value) -> Option<String> {
        if let Some(id) = v["id"].as_str().filter(|s| !s.is_empty()) {
            return Some(id.to_string());
        }
        let num = v["sub_id"]
            .as_u64()
            .or_else(|| v["sub_num"].as_u64())
            .and_then(|n| u16::try_from(n).ok())?;
        self.num_to_id.get(&num).cloned()
    }

    async fn remove_sub(&mut self, id: &str) {
        if let Some(mut old) = self.subs_by_id.remove(id) {
            old.shutdown().await;
            if self.num_to_id.get(&old.sub_id).map(String::as_str) == Some(id) {
                self.num_to_id.remove(&old.sub_id);
            }
            if self.focused.load(Ordering::Relaxed) == old.sub_id {
                let next_focus = self.num_to_id.keys().copied().next().unwrap_or(0);
                self.focused.store(next_focus, Ordering::Relaxed);
            }
            if let SubBackend::Local { block_id, .. } = old.backend {
                let _ = self.st.pty.own_block(&block_id, &self.bound_client_id, ResizeLeaseAction::Disown, None);
            }
        }
    }

    /// Execute `TERM_INPUT` locally with `(client_id, block_id, client_seq)` deduplication
    /// and true shim-accepted backpressure (FIFO per subscription, never blocking other
    /// multiplexed panes on the same WebSocket).
    ///
    /// - `client_seq == 0`: unsequenced, always written (never stored in dedup cache).
    /// - Already committed `client_seq > 0`: replies Tier-0 ACK (`ok: true, deduped: true`).
    /// - Currently in-flight `client_seq > 0`: replies Tier-0 ACK (`ok: false, deduped: false, error: "in_flight"`)
    ///   per PROTOCOL_V2 §2.1.1 so the client retains and retries it rather than discarding un-written input.
    /// - Failed or over-budget PTY write: rolled back in dedup cache so caller retry succeeds.
    #[allow(clippy::too_many_arguments)]
    fn write_local_input(
        &self,
        sub_key: &str,
        sub_id: u16,
        block_id: &str,
        input_tx: Option<&mpsc::Sender<LocalInputItem>>,
        queued_bytes: &AtomicUsize,
        client_seq: u64,
        bytes: Bytes,
    ) {
        if bytes.is_empty() {
            self.outbox.send_json(
                OutboxTier::Critical,
                &json!({
                    "t": "term_input_ack",
                    "id": sub_key,
                    "sub_id": sub_id,
                    "client_seq": client_seq,
                    "ok": true,
                    "deduped": false,
                }),
            );
            return;
        }
        let verdict = self
            .st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve(&self.bound_client_id, block_id, client_seq);
        match verdict {
            ReserveVerdict::Duplicate => {
                self.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({
                        "t": "term_input_ack",
                        "id": sub_key,
                        "sub_id": sub_id,
                        "client_seq": client_seq,
                        "ok": true,
                        "deduped": true,
                    }),
                );
                return;
            }
            ReserveVerdict::InFlight => {
                self.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({
                        "t": "term_input_ack",
                        "id": sub_key,
                        "sub_id": sub_id,
                        "client_seq": client_seq,
                        "ok": false,
                        "deduped": false,
                        "error": "in_flight",
                    }),
                );
                return;
            }
            ReserveVerdict::Accept => {}
        }
        let byte_len = bytes.len();
        let prev_bytes = queued_bytes.fetch_add(byte_len, Ordering::Relaxed);
        let over_budget = prev_bytes > 0 && prev_bytes.saturating_add(byte_len) > LOCAL_SUB_INPUT_MAX_BYTES;
        let send_err = if over_budget {
            "input queue byte budget exceeded"
        } else {
            match input_tx {
                Some(tx) => match tx.try_send(LocalInputItem { client_seq, bytes }) {
                    Ok(()) => return,
                    Err(mpsc::error::TrySendError::Full(_)) => "input queue full",
                    Err(mpsc::error::TrySendError::Closed(_)) => "subscription input closed",
                },
                None => "subscription input closed",
            }
        };
        let _ = queued_bytes.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            Some(cur.saturating_sub(byte_len))
        });
        self.st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rollback(&self.bound_client_id, block_id, client_seq);
        self.outbox.send_json(
            OutboxTier::Critical,
            &json!({
                "t": "term_input_ack",
                "id": sub_key,
                "sub_id": sub_id,
                "client_seq": client_seq,
                "ok": false,
                "deduped": false,
                "error": send_err,
            }),
        );
    }

    fn handle_binary(&mut self, raw: &[u8]) {
        let Some((ftype, sub_id, seq, payload)) = unpack_frame(raw) else { return };
        if ftype == FTYPE_PING_PONG {
            self.outbox.send_binary(OutboxTier::Critical, pack_frame(FTYPE_PING_PONG, sub_id, seq, payload));
            return;
        }
        let Some(id) = self.num_to_id.get(&sub_id).cloned() else { return };
        let Some(entry) = self.subs_by_id.get(&id) else { return };
        match (ftype, &entry.backend) {
            (
                FTYPE_TERM_INPUT,
                SubBackend::Local {
                    block_id,
                    input_tx,
                    input_queued_bytes,
                    ..
                },
            ) => {
                let bid = block_id.clone();
                let itx = input_tx.clone();
                let iqb = Arc::clone(input_queued_bytes);
                self.hello_bound = true;
                self.write_local_input(
                    &id,
                    sub_id,
                    &bid,
                    itx.as_ref(),
                    &iqb,
                    seq,
                    Bytes::copy_from_slice(payload),
                );
            }
            (FTYPE_TERM_RESIZE, SubBackend::Local { block_id, .. }) => {
                self.hello_bound = true;
                if let Ok(v) = serde_json::from_slice::<Value>(payload) {
                    let cols = u16::try_from(v["cols"].as_u64().unwrap_or(0)).unwrap_or(0);
                    let rows = u16::try_from(v["rows"].as_u64().unwrap_or(0)).unwrap_or(0);
                    let pw = u16::try_from(v["pixel_w"].as_u64().unwrap_or(0)).unwrap_or(0);
                    let ph = u16::try_from(v["pixel_h"].as_u64().unwrap_or(0)).unwrap_or(0);
                    let action = parse_lease(v["lease"].as_str());
                    let sz = (cols > 0 && rows > 0).then(|| PaneSize::clamped(cols, rows, pw, ph));
                    let bid = block_id.clone();
                    if action == ResizeLeaseAction::Disown {
                        self.owned_blocks.remove(&bid);
                    } else {
                        self.owned_blocks.insert(bid.clone());
                    }
                    let _ = self.st.pty.own_block(&bid, &self.bound_client_id, action, sz);
                }
            }
            (FTYPE_TERM_SCROLLBACK_REQ, SubBackend::Local { block_id, .. }) => {
                let req: ScrollbackRequest = serde_json::from_slice(payload)
                    .unwrap_or(ScrollbackRequest { before_line: None, count: 200 });
                let count = req.count.clamp(1, 2000);
                if let Ok((start, total, lines)) = self.st.pty.scrollback_slice(block_id, req.before_line, count) {
                    let chunk = ScrollbackChunk { start_line: start, total_lines: total, lines };
                    if let Ok(pl) = serde_json::to_vec(&chunk) {
                        self.outbox.send_binary(OutboxTier::Bulk, pack_frame(FTYPE_TERM_SCROLLBACK, sub_id, 0, &pl));
                    }
                }
            }
            (FTYPE_TERM_INPUT | FTYPE_TERM_RESIZE | FTYPE_TERM_SCROLLBACK_REQ, SubBackend::Remote(b)) => {
                if let Err(err) = b.forward_binary(raw) {
                    if ftype == FTYPE_TERM_INPUT {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({
                                "t": "term_input_ack",
                                "id": id,
                                "sub_id": sub_id,
                                "client_seq": seq,
                                "ok": false,
                                "deduped": false,
                                "error": err,
                            }),
                        );
                    } else {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({ "t": "err", "id": id, "error": err }),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    async fn handle_text(&mut self, txt: String) {
        let Ok(v) = serde_json::from_str::<Value>(&txt) else {
            self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": "", "error": "invalid control JSON" }));
            return;
        };
        match v["t"].as_str().unwrap_or("") {
            "hello" => {
                if let Some(version) = v["protocol_version"].as_u64() {
                    if version != 2 {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({
                                "t": "err",
                                "id": "",
                                "error": format!("unsupported protocol_version: {version} (supported: 2)"),
                            }),
                        );
                        return;
                    }
                }
                let raw_requested = v["client_id"]
                    .as_str()
                    .or_else(|| v["reconnect_token"].as_str());
                let requested = match raw_requested {
                    Some(raw) if !raw.trim().is_empty() => match sanitize_client_id(raw) {
                        Some(cid) => Some(cid),
                        None => {
                            self.outbox.send_json(
                                OutboxTier::Critical,
                                &json!({
                                    "t": "err",
                                    "id": "",
                                    "error": "invalid client_id",
                                }),
                            );
                            return;
                        }
                    },
                    _ => None,
                };
                let (dedup_identity, identity_rebound) = if !self.hello_bound {
                    match requested {
                        Some(cid) => {
                            // First valid `hello` carrying a client identity locks
                            // dedup and lease ownership for this connection.
                            self.hello_bound = true;
                            let rebound = self.bound_client_id != cid;
                            (cid, rebound)
                        }
                        // A bare `{"t":"hello"}` probe without `client_id` echoes
                        // the current identity without consuming the one-time bind.
                        None => (self.bound_client_id.clone(), false),
                    }
                } else {
                    // A duplicate hello on an established connection is an identity
                    // probe only. It must not re-key input dedup or lease ownership.
                    (self.bound_client_id.clone(), false)
                };
                if identity_rebound {
                    // Lease ownership belongs to the identity that took it. Release
                    // previous leases and tear down any existing subscriptions before
                    // switching the dedup/lease key.
                    let mut old_entries: Vec<SubEntry> =
                        self.subs_by_id.drain().map(|(_, entry)| entry).collect();
                    self.num_to_id.clear();
                    self.focused.store(0, Ordering::Relaxed);
                    for entry in &mut old_entries {
                        entry.shutdown().await;
                        if let SubBackend::Local { block_id, .. } = &entry.backend {
                            let _ = self.st.pty.own_block(
                                block_id,
                                &self.bound_client_id,
                                ResizeLeaseAction::Disown,
                                None,
                            );
                        }
                    }
                    for bid in self.owned_blocks.drain() {
                        let _ = self.st.pty.own_block(
                            &bid,
                            &self.bound_client_id,
                            ResizeLeaseAction::Disown,
                            None,
                        );
                    }
                };
                self.bound_client_id = dedup_identity;
                self.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({
                        "t": "hello",
                        "version": APP_VERSION,
                        "host_id": self.st.host_id,
                        "node_ip": self.st.self_ip,
                        "proto": 2,
                        "client_id": self.bound_client_id,
                        "dedup_client_id": self.bound_client_id,
                        "boot_id": self.st.boot_id,
                    }),
                );
            }
            "ping" => {
                self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "pong", "ts": v["ts"].as_u64().unwrap_or(0) }));
            }
            "focus" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    if let Some(e) = self.subs_by_id.get(&id) {
                        self.focused.store(e.sub_id, Ordering::Relaxed);
                    }
                }
            }
            "sub" | "subscribe" => self.handle_subscribe(&v).await,
            "unsub" | "unsubscribe" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    self.remove_sub(&id).await;
                }
            }
            "term_pause" | "pause" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    if let Some(e) = self.subs_by_id.get(&id) {
                        match &e.backend {
                            SubBackend::Local { paused, .. } => paused.store(true, Ordering::Relaxed),
                            SubBackend::Remote(b) => {
                                let _ = b.forward_text(txt);
                            }
                        }
                    }
                }
            }
            "term_resume" | "resume" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    self.handle_resume(&id, v["since_seq"].as_u64().unwrap_or(0));
                }
            }
            "term_input" | "in" => self.handle_text_input(&v, txt),
            "own_block" => self.handle_own_block(&v, txt),
            "resize" => self.handle_text_resize(&v, txt),
            "roster_sub" => {
                self.roster_sub.store(true, Ordering::Relaxed);
                let data = build_cluster_roster_json(&self.st).await;
                self.outbox.send_json(OutboxTier::Background, &json!({ "t": "roster", "data": data }));
                self.outbox.send_json(OutboxTier::Background, &json!({ "t": "undo_close", "items": self.st.store.list_undo_close() }));
                self.outbox.send_json(OutboxTier::Background, &json!({ "t": "activity", "records": self.st.store.list_activities() }));
            }
            "roster_unsub" => self.roster_sub.store(false, Ordering::Relaxed),
            "events_sub" => {
                self.events_sub.store(true, Ordering::Relaxed);
                let data = build_cluster_roster_json(&self.st).await;
                self.outbox.send_json(OutboxTier::Background, &json!({ "t": "roster", "data": data }));
            }
            "layout_sync" => {
                let profile = v["profile"].as_str().unwrap_or("default");
                let payload = v["payload"].clone();
                if !payload.is_null() {
                    let rev = self.st.store.save_layout(profile, payload.clone());
                    let msg = json!({ "t": "layout_sync", "profile": profile, "revision": rev, "payload": payload });
                    // Broadcast delivers once to every connected WS session (including sender).
                    let _ = self.st.broadcast_tx.send(BroadcastEvent::LayoutSync(msg));
                }
            }
            _ => {}
        }
    }

    async fn handle_subscribe(&mut self, v: &Value) {
        let req_sub = v["sub_id"].as_u64().or_else(|| v["sub_num"].as_u64())
            .and_then(|n| u16::try_from(n).ok()).unwrap_or(0);
        let sub_id = self.alloc_sub_id(req_sub);
        let id = v["id"].as_str().filter(|s| !s.is_empty()).map(String::from)
            .unwrap_or_else(|| format!("sub-{sub_id}"));
        let node_ip = v["node_ip"].as_str().unwrap_or(&self.st.self_ip).trim().to_string();
        let name = v["name"].as_str().or_else(|| v["block_id"].as_str()).unwrap_or("").trim().to_string();
        let want_layout = v["layout"].as_bool().unwrap_or(false) || name == "__layout__";
        let remote_requested = !node_ip.is_empty() && node_ip != self.st.self_ip;
        let layout_only = want_layout && (name.is_empty() || name == "__layout__");
        if want_layout && !remote_requested {
            let tree = self.st.layout_tree.lock().unwrap_or_else(|e| e.into_inner()).clone();
            self.outbox.send_json(
                OutboxTier::Background,
                &json!({ "t": "layout_tree", "tree": tree }),
            );
        }
        let since_seq = v["since_seq"].as_u64().unwrap_or(0);
        let want_sb = v["want_scrollback"].as_bool().unwrap_or(false);
        if layout_only {
            if remote_requested {
                self.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({ "t": "err", "id": id, "error": "remote layout_only subscription unsupported" }),
                );
            }
            return;
        }
        if name.is_empty() {
            self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": id, "error": "missing block name" }));
            return;
        }

        // Once a terminal subscription begins, lock the active identity so a
        // subsequent `hello` cannot re-key dedup or leases mid-session.
        self.hello_bound = true;

        self.remove_sub(&id).await;
        if let Some(prev_id) = self.num_to_id.get(&sub_id).cloned() {
            self.remove_sub(&prev_id).await;
        }

        if remote_requested {
            let Some(peer) = self.st.cluster.get_peer(&node_ip) else {
                self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": id, "error": format!("unknown remote node: {node_ip}") }));
                return;
            };
            if self.focused.load(Ordering::Relaxed) == 0 {
                self.focused.store(sub_id, Ordering::Relaxed);
            }
            let bridge = RemoteBridge::spawn(
                peer.ws_v2_url(), self.bound_client_id.clone(), id.clone(), sub_id, node_ip, name, since_seq, want_sb,
                Arc::clone(&self.focused), self.outbox.clone(),
            );
            self.num_to_id.insert(sub_id, id.clone());
            self.subs_by_id.insert(id, SubEntry { sub_id, backend: SubBackend::Remote(bridge) });
            return;
        }

        let Some(block_id) = self.st.pty.resolve_block_id(&name) else {
            self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": id, "error": format!("session not found: {name}") }));
            return;
        };
        let attach = match self.st.pty.attach(&block_id, since_seq) {
            Ok(a) => a,
            Err(e) => {
                self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": id, "error": e.to_string() }));
                return;
            }
        };
        if self.focused.load(Ordering::Relaxed) == 0 {
            self.focused.store(sub_id, Ordering::Relaxed);
        }

        let tier = tier_for_sub(&self.focused, sub_id);
        self.outbox.send_json(tier, &json!({ "t": "geom", "id": id, "cols": attach.block.size.cols, "rows": attach.block.size.rows }));
        let init_seq = emit_attach_payload(&self.st, &block_id, sub_id, tier, want_sb, &attach, &self.outbox);

        let paused = Arc::new(AtomicBool::new(false));
        let last_sent_seq = Arc::new(AtomicU64::new(init_seq));
        let task = spawn_local_pump(
            &self.st, id.clone(), sub_id, block_id.clone(), attach.rx,
            Arc::clone(&paused), Arc::clone(&last_sent_seq), Arc::clone(&self.focused), self.outbox.clone(),
        );
        let (input_tx, input_rx) = mpsc::channel::<LocalInputItem>(LOCAL_SUB_INPUT_CAP);
        let input_queued_bytes = Arc::new(AtomicUsize::new(0));
        let input_closed = Arc::new(AtomicBool::new(false));
        let input_cancel = Arc::new(Notify::new());
        let input_task = spawn_local_input_task(
            self.st.clone(),
            self.bound_client_id.clone(),
            id.clone(),
            sub_id,
            block_id.clone(),
            self.outbox.clone(),
            input_rx,
            Arc::clone(&input_queued_bytes),
            Arc::clone(&input_closed),
            Arc::clone(&input_cancel),
        );
        self.num_to_id.insert(sub_id, id.clone());
        self.subs_by_id.insert(
            id,
            SubEntry {
                sub_id,
                backend: SubBackend::Local {
                    block_id,
                    paused,
                    last_sent_seq,
                    task,
                    input_tx: Some(input_tx),
                    input_queued_bytes,
                    input_closed,
                    input_cancel,
                    input_task,
                },
            },
        );
    }

    fn handle_resume(&mut self, id: &str, explicit_since: u64) {
        let Some(entry) = self.subs_by_id.get_mut(id) else { return };
        let sub_id = entry.sub_id;
        match &mut entry.backend {
            SubBackend::Remote(b) => {
                if let Err(err) = b.forward_text(json!({ "t": "term_resume", "id": id, "since_seq": explicit_since }).to_string()) {
                    self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": id, "error": err }));
                }
            }
            SubBackend::Local { block_id, paused, last_sent_seq, task, .. } => {
                task.abort();
                paused.store(false, Ordering::Relaxed);
                let eff_since = if explicit_since > 0 { explicit_since } else { last_sent_seq.load(Ordering::Relaxed) };
                let Ok(att) = self.st.pty.attach(block_id, eff_since) else { return };
                let tier = tier_for_sub(&self.focused, sub_id);
                let new_seq = emit_attach_payload(&self.st, block_id, sub_id, tier, false, &att, &self.outbox);
                last_sent_seq.store(new_seq, Ordering::Relaxed);
                *task = spawn_local_pump(
                    &self.st, id.to_string(), sub_id, block_id.clone(), att.rx,
                    Arc::clone(paused), Arc::clone(last_sent_seq), Arc::clone(&self.focused), self.outbox.clone(),
                );
            }
        }
    }

    fn handle_text_input(&mut self, v: &Value, raw_txt: String) {
        self.hello_bound = true;
        let client_seq = v["client_seq"].as_u64().unwrap_or(0);
        let raw_bytes = if let Some(b64) = v["data_b64"].as_str() {
            B64.decode(b64).unwrap_or_default()
        } else {
            v["data"].as_str().unwrap_or("").as_bytes().to_vec()
        };
        let Some(id) = self.resolve_sub_key(v) else { return };
        if let Some(entry) = self.subs_by_id.get(&id) {
            match &entry.backend {
                SubBackend::Local {
                    block_id,
                    input_tx,
                    input_queued_bytes,
                    ..
                } => {
                    self.write_local_input(
                        &id,
                        entry.sub_id,
                        block_id,
                        input_tx.as_ref(),
                        input_queued_bytes,
                        client_seq,
                        Bytes::from(raw_bytes),
                    );
                }
                SubBackend::Remote(b) => {
                    if let Err(err) = b.forward_text(raw_txt) {
                        self.outbox.send_json(
                            OutboxTier::Critical,
                            &json!({
                                "t": "term_input_ack",
                                "id": id,
                                "sub_id": entry.sub_id,
                                "client_seq": client_seq,
                                "ok": false,
                                "deduped": false,
                                "error": err,
                            }),
                        );
                    }
                }
            }
        }
    }

    fn handle_own_block(&mut self, v: &Value, raw_txt: String) {
        self.hello_bound = true;
        let node_ip = v["node_ip"].as_str().unwrap_or(&self.st.self_ip);
        let name = v["name"].as_str().or_else(|| v["block_id"].as_str()).unwrap_or("");
        if !node_ip.is_empty() && node_ip != self.st.self_ip {
            for e in self.subs_by_id.values() {
                if let SubBackend::Remote(b) = &e.backend {
                    let _ = b.forward_text(raw_txt.clone());
                }
            }
            return;
        }
        let action = parse_lease(v["action"].as_str());
        let cols = u16::try_from(v["cols"].as_u64().unwrap_or(0)).unwrap_or(0);
        let rows = u16::try_from(v["rows"].as_u64().unwrap_or(0)).unwrap_or(0);
        let pw = u16::try_from(v["pixel_w"].as_u64().unwrap_or(0)).unwrap_or(0);
        let ph = u16::try_from(v["pixel_h"].as_u64().unwrap_or(0)).unwrap_or(0);
        let sz = (cols > 0 && rows > 0).then(|| PaneSize::clamped(cols, rows, pw, ph));
        if let Some(bid) = self.st.pty.resolve_block_id(name) {
            if action == ResizeLeaseAction::Disown {
                self.owned_blocks.remove(&bid);
            } else {
                self.owned_blocks.insert(bid.clone());
            }
            let _ = self.st.pty.own_block(&bid, &self.bound_client_id, action, sz);
        }
    }

    fn handle_text_resize(&mut self, v: &Value, raw_txt: String) {
        self.hello_bound = true;
        let cols = u16::try_from(v["cols"].as_u64().unwrap_or(0)).unwrap_or(0);
        let rows = u16::try_from(v["rows"].as_u64().unwrap_or(0)).unwrap_or(0);
        if cols == 0 || rows == 0 { return; }
        let pw = u16::try_from(v["pixel_w"].as_u64().unwrap_or(0)).unwrap_or(0);
        let ph = u16::try_from(v["pixel_h"].as_u64().unwrap_or(0)).unwrap_or(0);
        let Some(id) = self.resolve_sub_key(v) else { return };
        if let Some(entry) = self.subs_by_id.get(&id) {
            match &entry.backend {
                SubBackend::Local { block_id, .. } => {
                    let bid = block_id.clone();
                    self.owned_blocks.insert(bid.clone());
                    let _ = self.st.pty.own_block(&bid, &self.bound_client_id, ResizeLeaseAction::Take, Some(PaneSize::clamped(cols, rows, pw, ph)));
                }
                SubBackend::Remote(b) => {
                    let _ = b.forward_text(raw_txt);
                }
            }
        }
    }
}

fn parse_lease(raw: Option<&str>) -> ResizeLeaseAction {
    match raw.unwrap_or("take") {
        "request" => ResizeLeaseAction::Request,
        "disown" => ResizeLeaseAction::Disown,
        _ => ResizeLeaseAction::Take,
    }
}
