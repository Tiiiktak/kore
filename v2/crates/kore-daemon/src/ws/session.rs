//! Unified Kore v2 WebSocket Multiplexer session driver (`/ws` & `kore-relay` tunnels).
//!
//! Speaks native `KORESNP1` (`0x02`), 12-byte `!BBHQ` binary frames (`0x01`–`0x09`),
//! JSON control frames, 4-tier priority outbox (`focus` -> Tier 1), lazy scrollback
//! pagination (Tier 3), and zero-copy multi-host remote bridging.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::Bytes;
use kore_proto::model::PaneSize;
use kore_proto::wire::{ResizeLeaseAction, ScrollbackChunk, ScrollbackRequest};
use kore_proto::APP_VERSION;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::api::cluster::build_cluster_roster_json;
use crate::server::DaemonState;
use crate::ws::dedup::sanitize_client_id;
use crate::ws::outbox::{OutboxTier, PriorityOutbox, WsFrame};
use crate::ws::pump::{emit_attach_payload, spawn_broadcast_pusher, spawn_local_pump};
use crate::ws::remote_bridge::RemoteBridge;
use crate::ws::{
    pack_frame, tier_for_sub, unpack_frame, BroadcastEvent, FTYPE_PING_PONG, FTYPE_TERM_INPUT,
    FTYPE_TERM_RESIZE, FTYPE_TERM_SCROLLBACK, FTYPE_TERM_SCROLLBACK_REQ,
};

enum SubBackend {
    Local {
        block_id: String,
        paused: Arc<AtomicBool>,
        last_sent_seq: Arc<AtomicU64>,
        task: JoinHandle<()>,
    },
    Remote(RemoteBridge),
}

struct SubEntry {
    sub_id: u16,
    backend: SubBackend,
}

impl SubEntry {
    fn abort(&self) {
        match &self.backend {
            SubBackend::Local { task, .. } => task.abort(),
            SubBackend::Remote(bridge) => bridge.abort(),
        }
    }
}

struct SessionCtx {
    st: DaemonState,
    client_id: String,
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
        client_id,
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
    ctx.cleanup();
    ctx.outbox.close();
}

impl SessionCtx {
    fn cleanup(&mut self) {
        for (_, entry) in self.subs_by_id.drain() {
            entry.abort();
            if let SubBackend::Local { block_id, .. } = entry.backend {
                let _ = self.st.pty.own_block(&block_id, &self.client_id, ResizeLeaseAction::Disown, None);
            }
        }
        for bid in self.owned_blocks.drain() {
            let _ = self.st.pty.own_block(&bid, &self.client_id, ResizeLeaseAction::Disown, None);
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

    fn remove_sub(&mut self, id: &str) {
        if let Some(old) = self.subs_by_id.remove(id) {
            old.abort();
            if self.num_to_id.get(&old.sub_id).map(String::as_str) == Some(id) {
                self.num_to_id.remove(&old.sub_id);
            }
            if self.focused.load(Ordering::Relaxed) == old.sub_id {
                let next_focus = self.num_to_id.keys().copied().next().unwrap_or(0);
                self.focused.store(next_focus, Ordering::Relaxed);
            }
            if let SubBackend::Local { block_id, .. } = old.backend {
                let _ = self.st.pty.own_block(&block_id, &self.client_id, ResizeLeaseAction::Disown, None);
            }
        }
    }

    /// Execute `TERM_INPUT` locally with `(client_id, block_id, client_seq)` deduplication.
    ///
    /// - `client_seq == 0`: unsequenced, always written (never stored in dedup cache).
    /// - Duplicate `client_seq > 0`: skips PTY write, still replies Tier-0 ACK (`ok: true, deduped: true`).
    /// - Failed PTY write: NOT recorded in dedup cache so caller retry succeeds once recovered.
    fn write_local_input(
        &self,
        sub_key: &str,
        sub_id: u16,
        block_id: &str,
        client_seq: u64,
        bytes: Bytes,
    ) {
        let already_seen = self
            .st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_duplicate(&self.client_id, block_id, client_seq);
        if already_seen {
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
        let res = self.st.pty.write_input(block_id, bytes);
        if res.is_ok() {
            self.st
                .input_dedup
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record_success(&self.client_id, block_id, client_seq);
        }
        let mut ack = json!({
            "t": "term_input_ack",
            "id": sub_key,
            "sub_id": sub_id,
            "client_seq": client_seq,
            "ok": res.is_ok(),
            "deduped": false,
        });
        if let Err(e) = res {
            ack["error"] = json!(e.to_string());
        }
        self.outbox.send_json(OutboxTier::Critical, &ack);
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
            (FTYPE_TERM_INPUT, SubBackend::Local { block_id, .. }) => {
                self.write_local_input(&id, sub_id, block_id, seq, Bytes::copy_from_slice(payload));
            }
            (FTYPE_TERM_RESIZE, SubBackend::Local { block_id, .. }) => {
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
                    let _ = self.st.pty.own_block(&bid, &self.client_id, action, sz);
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
                b.forward_binary(raw);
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
                let requested = v["client_id"]
                    .as_str()
                    .or_else(|| v["reconnect_token"].as_str())
                    .and_then(sanitize_client_id);
                if let Some(cid) = requested {
                    self.client_id = cid;
                }
                self.outbox.send_json(
                    OutboxTier::Critical,
                    &json!({
                        "t": "hello",
                        "version": APP_VERSION,
                        "host_id": self.st.host_id,
                        "node_ip": self.st.self_ip,
                        "proto": 2,
                        "client_id": self.client_id,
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
            "sub" | "subscribe" => self.handle_subscribe(&v),
            "unsub" | "unsubscribe" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    self.remove_sub(&id);
                }
            }
            "term_pause" | "pause" => {
                if let Some(id) = self.resolve_sub_key(&v) {
                    if let Some(e) = self.subs_by_id.get(&id) {
                        match &e.backend {
                            SubBackend::Local { paused, .. } => paused.store(true, Ordering::Relaxed),
                            SubBackend::Remote(b) => b.forward_text(txt),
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
                    self.outbox.send_json(OutboxTier::Background, &msg);
                    let _ = self.st.broadcast_tx.send(BroadcastEvent::LayoutSync(msg));
                }
            }
            _ => {}
        }
    }

    fn handle_subscribe(&mut self, v: &Value) {
        let req_sub = v["sub_id"].as_u64().or_else(|| v["sub_num"].as_u64())
            .and_then(|n| u16::try_from(n).ok()).unwrap_or(0);
        let sub_id = self.alloc_sub_id(req_sub);
        let id = v["id"].as_str().filter(|s| !s.is_empty()).map(String::from)
            .unwrap_or_else(|| format!("sub-{sub_id}"));
        let node_ip = v["node_ip"].as_str().unwrap_or(&self.st.self_ip).trim().to_string();
        let name = v["name"].as_str().or_else(|| v["block_id"].as_str()).unwrap_or("").trim().to_string();
        let since_seq = v["since_seq"].as_u64().unwrap_or(0);
        let want_sb = v["want_scrollback"].as_bool().unwrap_or(false);
        if name.is_empty() {
            self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": id, "error": "missing block name" }));
            return;
        }

        self.remove_sub(&id);
        if let Some(prev_id) = self.num_to_id.get(&sub_id).cloned() {
            self.remove_sub(&prev_id);
        }
        if self.focused.load(Ordering::Relaxed) == 0 {
            self.focused.store(sub_id, Ordering::Relaxed);
        }

        if !node_ip.is_empty() && node_ip != self.st.self_ip {
            let Some(peer) = self.st.cluster.get_peer(&node_ip) else {
                self.outbox.send_json(OutboxTier::Critical, &json!({ "t": "err", "id": id, "error": format!("unknown remote node: {node_ip}") }));
                return;
            };
            let bridge = RemoteBridge::spawn(
                peer.ws_v2_url(), self.client_id.clone(), id.clone(), sub_id, node_ip, name, since_seq, want_sb,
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

        let tier = tier_for_sub(&self.focused, sub_id);
        self.outbox.send_json(tier, &json!({ "t": "geom", "id": id, "cols": attach.block.size.cols, "rows": attach.block.size.rows }));
        let init_seq = emit_attach_payload(&self.st, &block_id, sub_id, tier, want_sb, &attach, &self.outbox);

        let paused = Arc::new(AtomicBool::new(false));
        let last_sent_seq = Arc::new(AtomicU64::new(init_seq));
        let task = spawn_local_pump(
            &self.st, id.clone(), sub_id, block_id.clone(), attach.rx,
            Arc::clone(&paused), Arc::clone(&last_sent_seq), Arc::clone(&self.focused), self.outbox.clone(),
        );
        self.num_to_id.insert(sub_id, id.clone());
        self.subs_by_id.insert(id, SubEntry { sub_id, backend: SubBackend::Local { block_id, paused, last_sent_seq, task } });
    }

    fn handle_resume(&mut self, id: &str, explicit_since: u64) {
        let Some(entry) = self.subs_by_id.get_mut(id) else { return };
        let sub_id = entry.sub_id;
        match &mut entry.backend {
            SubBackend::Remote(b) => b.forward_text(json!({ "t": "term_resume", "id": id, "since_seq": explicit_since }).to_string()),
            SubBackend::Local { block_id, paused, last_sent_seq, task } => {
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

    fn handle_text_input(&self, v: &Value, raw_txt: String) {
        let client_seq = v["client_seq"].as_u64().unwrap_or(0);
        let raw_bytes = if let Some(b64) = v["data_b64"].as_str() {
            B64.decode(b64).unwrap_or_default()
        } else {
            v["data"].as_str().unwrap_or("").as_bytes().to_vec()
        };
        let Some(id) = self.resolve_sub_key(v) else { return };
        if let Some(entry) = self.subs_by_id.get(&id) {
            match &entry.backend {
                SubBackend::Local { block_id, .. } => {
                    self.write_local_input(&id, entry.sub_id, block_id, client_seq, Bytes::from(raw_bytes));
                }
                SubBackend::Remote(b) => b.forward_text(raw_txt),
            }
        }
    }

    fn handle_own_block(&mut self, v: &Value, raw_txt: String) {
        let node_ip = v["node_ip"].as_str().unwrap_or(&self.st.self_ip);
        let name = v["name"].as_str().or_else(|| v["block_id"].as_str()).unwrap_or("");
        if !node_ip.is_empty() && node_ip != self.st.self_ip {
            for e in self.subs_by_id.values() {
                if let SubBackend::Remote(b) = &e.backend {
                    b.forward_text(raw_txt.clone());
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
            let _ = self.st.pty.own_block(&bid, &self.client_id, action, sz);
        }
    }

    fn handle_text_resize(&mut self, v: &Value, raw_txt: String) {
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
                    let _ = self.st.pty.own_block(&bid, &self.client_id, ResizeLeaseAction::Take, Some(PaneSize::clamped(cols, rows, pw, ph)));
                }
                SubBackend::Remote(b) => b.forward_text(raw_txt),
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
