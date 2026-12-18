//! Full Workbench WebSocket v3 handler (`/ws?proto=3`) backed natively by Rust `PtyManager` + `kore-vt`,
//! with transparent multi-host remote WS v3 terminal bridging (`node_ip != self_ip`).
//!
//! Speaks the exact 12-byte `!BBHQ` binary wire v3 contract (`[ver=1, ftype, sub_id, seq]`):
//! - Synchronous uncompressed `GHOSTSNP\x01\x00` viewport-first TLV snapshots (<1ms TTFF)
//! - Exact cursor/autowrap/alt-screen/SGR-mouse/canonical-echo mode restoration
//! - `term_input_ack` pipelined input flow control (zero 16-keystroke deadlock!)
//! - Race-free `term_pause`/`term_resume` using server-tracked `last_sent_seq` + `FTYPE_TERM_SEQ_GAP`
//! - `apc_nonce` + `FTYPE_TERM_APC_EVENT` (`child_exited`, `session_woken`)
//! - WS `layout_sync` & `undo_close` persistence + bounded backpressure channels

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use kore_proto::model::{mode_bits, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::wire::ResizeLeaseAction;
use kore_pty::{BlockEvent, CreateBlockOpts};
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use uuid::Uuid;

use crate::server::DaemonState;
use crate::state_store::{unix_now, UndoCloseRecord};
use crate::web_api::{build_capabilities_json, build_cluster_roster_json, build_local_roster_json};

const WIRE_VERSION: u8 = 1;
const FTYPE_TERM_DATA: u8 = 0x01;
const FTYPE_TERM_SNAPSHOT: u8 = 0x02;
const FTYPE_TERM_INPUT: u8 = 0x03;
const FTYPE_TERM_RESUME_REQ: u8 = 0x04;
const FTYPE_TERM_RESUME_ACK: u8 = 0x05;
const FTYPE_TERM_SEQ_GAP: u8 = 0x06;
const FTYPE_TERM_APC_EVENT: u8 = 0x07;

const GHOSTSNP_MAGIC: &[u8; 10] = b"GHOSTSNP\x01\x00";
const GHOSTSNP_TAG_VIEWPORT: u8 = 1;
const GHOSTSNP_TAG_SCROLLBACK: u8 = 2;
const GHOSTSNP_TAG_MODES: u8 = 3;
const GHOSTSNP_TAG_FINISH: u8 = 6;

const SNAPSHOT_MODE_ALT_SCREEN: u8 = 1 << 0;
const SNAPSHOT_MODE_CURSOR_VISIBLE: u8 = 1 << 1;
const SNAPSHOT_MODE_MOUSE_ANY: u8 = 1 << 2;
const SNAPSHOT_MODE_MOUSE_SGR: u8 = 1 << 3;
const SNAPSHOT_MODE_BRACKETED_PASTE: u8 = 1 << 4;
const SNAPSHOT_MODE_CANONICAL_ECHO: u8 = 1 << 5;

const OUTBOUND_CH_CAP: usize = 512;

/// Pack a v3 12-byte `!BBHQ` frame: `[ver=1][ftype][sub_num:u16_be][seq:u64_be][payload]`.
pub fn pack_v3_frame(ftype: u8, sub_num: u16, seq: u64, payload: &[u8]) -> Vec<u8> {
    let mut buf = BytesMut::with_capacity(12 + payload.len());
    buf.put_u8(WIRE_VERSION);
    buf.put_u8(ftype);
    buf.put_u16(sub_num);
    buf.put_u64(seq);
    buf.put_slice(payload);
    buf.to_vec()
}

/// Encode a synchronous uncompressed `GHOSTSNP\x01\x00` TLV snapshot restoring alt-screen,
/// autowrap (`?7h`), exact cursor coordinates, cursor visibility (`?25h/l`), and DEC modes.
pub fn encode_ghostsnp_viewport(vp: &ViewportSnapshot, scrollback_tail: &[String]) -> Vec<u8> {
    let mut mode_byte: u8 = 0;
    let in_alt = (vp.mode_bits & mode_bits::ALT_SCREEN) != 0;
    if in_alt {
        mode_byte |= SNAPSHOT_MODE_ALT_SCREEN;
    }
    let cur_vis = vp.cursor.visible || (vp.mode_bits & mode_bits::CURSOR_VISIBLE) != 0;
    if cur_vis {
        mode_byte |= SNAPSHOT_MODE_CURSOR_VISIBLE;
    }
    if (vp.mode_bits & mode_bits::MOUSE_ANY) != 0 {
        mode_byte |= SNAPSHOT_MODE_MOUSE_ANY;
    }
    if (vp.mode_bits & mode_bits::MOUSE_SGR) != 0 {
        mode_byte |= SNAPSHOT_MODE_MOUSE_SGR;
    }
    if (vp.mode_bits & mode_bits::BRACKETED_PASTE) != 0 {
        mode_byte |= SNAPSHOT_MODE_BRACKETED_PASTE;
    }
    if (vp.mode_bits & mode_bits::CANONICAL_ECHO) != 0 {
        mode_byte |= SNAPSHOT_MODE_CANONICAL_ECHO;
    }

    // Build complete atomic viewport restore stream:
    // terminal.ts disables ?7l & ?25l before writing scrollback, so viewport MUST restore them!
    let mut vp_bytes = Vec::with_capacity(vp.viewport_ansi.len() + 96);
    if in_alt {
        vp_bytes.extend_from_slice(b"\x1b[?1049h");
    }
    vp_bytes.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[H");
    vp_bytes.extend_from_slice(vp.viewport_ansi.as_bytes());
    vp_bytes.extend_from_slice(b"\x1b[0m");
    if (vp.mode_bits & mode_bits::AUTO_WRAP) != 0 || vp.mode_bits == 0 {
        vp_bytes.extend_from_slice(b"\x1b[?7h");
    } else {
        vp_bytes.extend_from_slice(b"\x1b[?7l");
    }
    if (vp.mode_bits & mode_bits::BRACKETED_PASTE) != 0 {
        vp_bytes.extend_from_slice(b"\x1b[?2004h");
    }
    if (vp.mode_bits & mode_bits::APP_CURSOR_KEYS) != 0 {
        vp_bytes.extend_from_slice(b"\x1b[?1h");
    }
    let cup = format!("\x1b[{};{}H", vp.cursor.y.saturating_add(1), vp.cursor.x.saturating_add(1));
    vp_bytes.extend_from_slice(cup.as_bytes());
    vp_bytes.extend_from_slice(if cur_vis { b"\x1b[?25h" } else { b"\x1b[?25l" });

    // Compact recent scrollback tail ONLY if primary screen and total stays < 24 KiB
    let sb_bytes = if !in_alt && !scrollback_tail.is_empty() {
        let joined = scrollback_tail.join("\r\n");
        if joined.len() <= 24 * 1024 {
            joined.into_bytes()
        } else {
            let mut acc = Vec::new();
            let mut total = 0usize;
            for line in scrollback_tail.iter().rev() {
                if total + line.len() + 2 > 20 * 1024 {
                    break;
                }
                acc.push(line.as_str());
                total += line.len() + 2;
            }
            acc.reverse();
            acc.join("\r\n").into_bytes()
        }
    } else {
        Vec::new()
    };

    let mut out = BytesMut::with_capacity(10 + 15 + 5 + vp_bytes.len() + 5 + sb_bytes.len() + 9);
    out.put_slice(GHOSTSNP_MAGIC);

    // Tag 3: MODES (!HHHHBB = cols, rows, cx, cy, mode_bits, comp_flag=0)
    out.put_u8(GHOSTSNP_TAG_MODES);
    out.put_u32(10);
    out.put_u16(vp.size.cols);
    out.put_u16(vp.size.rows);
    out.put_u16(vp.cursor.x);
    out.put_u16(vp.cursor.y);
    out.put_u8(mode_byte);
    out.put_u8(0);

    // Tag 1: VIEWPORT
    out.put_u8(GHOSTSNP_TAG_VIEWPORT);
    out.put_u32(vp_bytes.len() as u32);
    out.put_slice(&vp_bytes);

    // Tag 2: optional compact SCROLLBACK
    if !sb_bytes.is_empty() {
        out.put_u8(GHOSTSNP_TAG_SCROLLBACK);
        out.put_u32(sb_bytes.len() as u32);
        out.put_slice(&sb_bytes);
    }

    // Tag 6: FINISH + IEEE CRC32 over all preceding bytes
    let crc = crc32fast::hash(&out);
    out.put_u8(GHOSTSNP_TAG_FINISH);
    out.put_u32(4);
    out.put_u32(crc);
    out.to_vec()
}

enum SubBackend {
    Local {
        block_id: String,
        paused: Arc<AtomicBool>,
        last_sent_seq: Arc<AtomicU64>,
        task: JoinHandle<()>,
    },
    Remote {
        peer_tx: mpsc::Sender<TungMsg>,
        task: JoinHandle<()>,
    },
}

struct WebSubEntry {
    sub_num: u16,
    backend: SubBackend,
}

impl WebSubEntry {
    fn abort(&self) {
        match &self.backend {
            SubBackend::Local { task, .. } => task.abort(),
            SubBackend::Remote { task, .. } => task.abort(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_local_pump(
    st: &DaemonState,
    id: String,
    sub_num: u16,
    block_id: String,
    mut rx: broadcast::Receiver<BlockEvent>,
    paused: Arc<AtomicBool>,
    last_sent_seq: Arc<AtomicU64>,
    apc_nonce: u64,
    tx: mpsc::Sender<Message>,
) -> JoinHandle<()> {
    let pty_c = Arc::clone(&st.pty);
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(BlockEvent::Data { seq, bytes }) => {
                    if paused.load(Ordering::Relaxed) {
                        continue;
                    }
                    last_sent_seq.store(seq, Ordering::Relaxed);
                    let send_ok = if sub_num > 0 {
                        tx.try_send(Message::Binary(pack_v3_frame(FTYPE_TERM_DATA, sub_num, seq, &bytes)))
                            .is_ok()
                    } else {
                        try_send_json(
                            &tx,
                            &json!({
                                "t": "out",
                                "id": id,
                                "b64": B64.encode(&bytes),
                                "seq": seq,
                            }),
                        )
                    };
                    if !send_ok && tx.is_closed() {
                        break;
                    }
                }
                Ok(BlockEvent::Resized { size }) => {
                    if !try_send_json(
                        &tx,
                        &json!({ "t": "geom", "id": id, "cols": size.cols, "rows": size.rows }),
                    ) && tx.is_closed()
                    {
                        break;
                    }
                }
                Ok(BlockEvent::Exited { exit_code, .. }) => {
                    if sub_num > 0 {
                        let ev = serde_json::to_vec(&json!({
                            "type": "child_exited",
                            "exit_code": exit_code,
                        }))
                        .unwrap_or_default();
                        let _ = tx.try_send(Message::Binary(pack_v3_frame(
                            FTYPE_TERM_APC_EVENT,
                            sub_num,
                            apc_nonce,
                            &ev,
                        )));
                    }
                }
                Ok(BlockEvent::Woken { .. }) => {
                    if sub_num > 0 {
                        let ev = serde_json::to_vec(&json!({ "type": "session_woken" })).unwrap_or_default();
                        let _ = tx.try_send(Message::Binary(pack_v3_frame(
                            FTYPE_TERM_APC_EVENT,
                            sub_num,
                            apc_nonce,
                            &ev,
                        )));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if !paused.load(Ordering::Relaxed) {
                        if let Ok(att) = pty_c.attach(&block_id, 0) {
                            if let Some(vp) = att.viewport {
                                last_sent_seq.store(vp.seq, Ordering::Relaxed);
                                if sub_num > 0 {
                                    let _ = tx.try_send(Message::Binary(pack_v3_frame(
                                        FTYPE_TERM_SEQ_GAP,
                                        sub_num,
                                        vp.seq,
                                        b"{}",
                                    )));
                                    let snap = encode_ghostsnp_viewport(&vp, &[]);
                                    let _ = tx.try_send(Message::Binary(pack_v3_frame(
                                        FTYPE_TERM_SNAPSHOT,
                                        sub_num,
                                        vp.seq,
                                        &snap,
                                    )));
                                } else {
                                    let _ = try_send_json(
                                        &tx,
                                        &json!({
                                            "t": "prime",
                                            "id": id,
                                            "cols": vp.size.cols,
                                            "rows": vp.size.rows,
                                            "cx": vp.cursor.x,
                                            "cy": vp.cursor.y,
                                            "text": format!("\x1b[2J\x1b[H{}", vp.viewport_ansi),
                                            "seq": vp.seq,
                                        }),
                                    );
                                }
                            }
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

fn spawn_remote_sub_bridge(
    ws_url: String,
    local_id: String,
    local_sub_num: u16,
    node_ip: String,
    name: String,
    since_seq: u64,
    out_tx: mpsc::Sender<Message>,
) -> (mpsc::Sender<TungMsg>, JoinHandle<()>) {
    let (peer_tx, mut peer_rx) = mpsc::channel::<TungMsg>(256);
    let task = tokio::spawn(async move {
        let Ok((ws, _)) = tokio_tungstenite::connect_async(&ws_url).await else {
            let _ = try_send_json(
                &out_tx,
                &json!({ "t": "err", "id": local_id, "error": format!("remote host {node_ip} unreachable") }),
            );
            return;
        };
        let (mut sink, mut stream) = ws.split();
        let sub_cmd = json!({
            "t": "sub",
            "id": local_id,
            "sub_num": if local_sub_num > 0 { 1 } else { 0 },
            "binary": local_sub_num > 0,
            "node_ip": node_ip,
            "name": name,
            "since_seq": since_seq,
        });
        if sink.send(TungMsg::Text(sub_cmd.to_string())).await.is_err() {
            return;
        }

        let mut writer = tokio::spawn(async move {
            while let Some(msg) = peer_rx.recv().await {
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
        });

        loop {
            tokio::select! {
                _ = &mut writer => break,
                next = stream.next() => {
                    match next {
                        Some(Ok(TungMsg::Binary(mut raw))) => {
                            // Remap upstream sub_num (1) -> browser's local_sub_num in-place!
                            if raw.len() >= 12 && raw[0] == WIRE_VERSION && local_sub_num > 0 {
                                let be = local_sub_num.to_be_bytes();
                                raw[2] = be[0];
                                raw[3] = be[1];
                                if out_tx.try_send(Message::Binary(raw)).is_err() && out_tx.is_closed() {
                                    break;
                                }
                            }
                        }
                        Some(Ok(TungMsg::Text(txt))) => {
                            if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                                // Forward subscription-scoped frames (geom, term_input_ack, err, prime, out)
                                if v["id"].as_str() == Some(local_id.as_str())
                                    && !try_send_json(&out_tx, &v)
                                    && out_tx.is_closed()
                                {
                                    break;
                                }
                            }
                        }
                        Some(Ok(TungMsg::Close(_))) | None | Some(Err(_)) => break,
                        _ => {}
                    }
                }
            }
        }
        writer.abort();
    });
    (peer_tx, task)
}

pub async fn handle_workbench_ws(st: DaemonState, socket: WebSocket) {
    let client_id = format!("web_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let reconnect_token = format!("rt_{}", &Uuid::new_v4().simple().to_string()[..16]);
    let apc_nonce: u64 = (Uuid::new_v4().as_u128() as u64) | 1;

    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::channel::<Message>(OUTBOUND_CH_CAP);

    let mut writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    // Send v3 `hello` immediately on upgrade so client enters 1-RTT `session.bootstrap`
    let _ = try_send_json(
        &out_tx,
        &json!({
            "t": "hello",
            "protocol_version": 3,
            "client_id": client_id,
            "reconnect_token": reconnect_token,
            "apc_nonce": apc_nonce.to_string(),
            "broker_seq": st.store.next_seq(),
            "server_capabilities": {
                "binary_frames": true,
                "ghostsnp": true,
                "term_pause": true,
                "own_block": true,
                "native_rust_v2": true,
            }
        }),
    );

    let mut roster_rx = st.roster_tx.subscribe();
    let roster_out_tx = out_tx.clone();
    let roster_st = st.clone();
    let roster_subscribed = Arc::new(AtomicBool::new(false));
    let roster_sub_flag = Arc::clone(&roster_subscribed);
    let roster_pusher = tokio::spawn(async move {
        let mut periodic = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tokio::select! {
                res = roster_rx.recv() => {
                    if matches!(res, Err(broadcast::error::RecvError::Closed)) {
                        break;
                    }
                    if roster_sub_flag.load(Ordering::Relaxed) {
                        let roster = build_cluster_roster_json(&roster_st).await;
                        if !try_send_json(&roster_out_tx, &json!({
                            "t": "roster_update",
                            "seq": roster_st.store.next_seq(),
                            "roster": roster,
                        })) && roster_out_tx.is_closed() {
                            break;
                        }
                    }
                }
                _ = periodic.tick() => {
                    if roster_sub_flag.load(Ordering::Relaxed) {
                        let roster = build_cluster_roster_json(&roster_st).await;
                        if !try_send_json(&roster_out_tx, &json!({
                            "t": "roster_update",
                            "seq": roster_st.store.next_seq(),
                            "roster": roster,
                        })) && roster_out_tx.is_closed() {
                            break;
                        }
                    }
                }
            }
        }
    });

    let mut subs_by_id: HashMap<String, WebSubEntry> = HashMap::new();
    let mut num_to_id: HashMap<u16, String> = HashMap::new();
    let mut owned_blocks: HashSet<String> = HashSet::new();

    loop {
        tokio::select! {
            _ = &mut writer => break,
            next = stream.next() => {
                let Some(Ok(msg)) = next else { break };
                match msg {
                    Message::Binary(raw) => {
                        if raw.len() >= 12 && raw[0] == WIRE_VERSION {
                            let ftype = raw[1];
                            let sub_num = u16::from_be_bytes([raw[2], raw[3]]);
                            let seq_hdr = u64::from_be_bytes(raw[4..12].try_into().unwrap_or([0; 8]));
                            let payload = &raw[12..];
                            match ftype {
                                FTYPE_TERM_INPUT => {
                                    if let Some(id) = num_to_id.get(&sub_num).cloned() {
                                        if let Some(entry) = subs_by_id.get(&id) {
                                            match &entry.backend {
                                                SubBackend::Local { block_id, .. } => {
                                                    let res = st.pty.write_input(block_id, Bytes::copy_from_slice(payload));
                                                    let _ = try_send_json(
                                                        &out_tx,
                                                        &json!({
                                                            "t": "term_input_ack",
                                                            "id": id,
                                                            "client_seq": seq_hdr,
                                                            "ok": res.is_ok(),
                                                            "error": res.err().map(|e| e.to_string()),
                                                        }),
                                                    );
                                                }
                                                SubBackend::Remote { peer_tx, .. } => {
                                                    let mut fwd = raw.clone();
                                                    let be = 1u16.to_be_bytes();
                                                    fwd[2] = be[0];
                                                    fwd[3] = be[1];
                                                    let _ = peer_tx.try_send(TungMsg::Binary(fwd));
                                                }
                                            }
                                        }
                                    }
                                }
                                FTYPE_TERM_RESUME_REQ => {
                                    if let Some(id) = num_to_id.get(&sub_num).cloned() {
                                        handle_resume_sub(&st, &id, seq_hdr, apc_nonce, &mut subs_by_id, &out_tx);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Message::Text(txt) => {
                        let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
                        let t = v["t"].as_str().unwrap_or("");
                        match t {
                            "ping" => {
                                let ts = v["ts"].as_u64().unwrap_or(0);
                                let _ = try_send_json(&out_tx, &json!({ "t": "pong", "ts": ts }));
                            }
                            "client_hello" => {
                                let _ = try_send_json(
                                    &out_tx,
                                    &json!({
                                        "t": "welcome",
                                        "protocol_version": 3,
                                        "client_id": client_id,
                                        "reconnect_token": reconnect_token,
                                        "apc_nonce": apc_nonce.to_string(),
                                        "binary": true,
                                    }),
                                );
                            }
                            "session.bootstrap" => {
                                roster_subscribed.store(true, Ordering::Relaxed);
                                let req_id = v["req_id"].as_str().unwrap_or("");
                                let (rev, layout_payload) = st.store.get_layout("default");
                                let layout_obj = layout_payload
                                    .map(|p| json!({ "revision": rev, "payload": p }))
                                    .unwrap_or(Value::Null);
                                let roster = build_cluster_roster_json(&st).await;
                                let _ = try_send_json(
                                    &out_tx,
                                    &json!({
                                        "t": "session.bootstrap_ok",
                                        "req_id": req_id,
                                        "seq": st.store.next_seq(),
                                        "roster": roster,
                                        "capabilities": build_capabilities_json(&st),
                                        "activities": st.store.list_activities(),
                                        "undoable": st.store.list_undo_close(),
                                        "tunnels": [],
                                        "layout": layout_obj,
                                    }),
                                );
                            }
                            "roster_sub" => {
                                roster_subscribed.store(true, Ordering::Relaxed);
                                let roster = build_cluster_roster_json(&st).await;
                                let _ = try_send_json(
                                    &out_tx,
                                    &json!({
                                        "t": "roster_snapshot",
                                        "seq": st.store.next_seq(),
                                        "roster": roster,
                                    }),
                                );
                                let _ = try_send_json(
                                    &out_tx,
                                    &json!({
                                        "t": "capabilities",
                                        "seq": st.store.next_seq(),
                                        "manifest": build_capabilities_json(&st),
                                    }),
                                );
                            }
                            "roster_unsub" => {
                                roster_subscribed.store(false, Ordering::Relaxed);
                            }
                            "layout_sync" => {
                                let profile = v["profile"].as_str().unwrap_or("default");
                                let payload = v["payload"].clone();
                                if !payload.is_null() {
                                    let rev = st.store.save_layout(profile, payload.clone());
                                    let _ = try_send_json(
                                        &out_tx,
                                        &json!({
                                            "t": "layout_sync",
                                            "profile": profile,
                                            "revision": rev,
                                            "payload": payload,
                                            "client_id": client_id,
                                        }),
                                    );
                                }
                            }
                            "undo_close" => {
                                match v["action"].as_str().unwrap_or("") {
                                    "close" => {
                                        let name = v["name"].as_str().unwrap_or("");
                                        let secs = v["undoable_for_secs"].as_u64().unwrap_or(60).clamp(5, 600);
                                        let now = unix_now();
                                        let blk = st.pty.get_block(name);
                                        let rec = UndoCloseRecord {
                                            undo_id: format!("undo_{}", &Uuid::new_v4().simple().to_string()[..10]),
                                            node_ip: v["node_ip"].as_str().unwrap_or(&st.self_ip).to_string(),
                                            name: blk.as_ref().map(|b| b.name.clone()).unwrap_or_else(|| name.to_string()),
                                            entity_id: blk.as_ref().map(|b| b.id.clone()).unwrap_or_default(),
                                            label: blk.as_ref().map(|b| b.title.clone()).unwrap_or_default(),
                                            provider: blk
                                                .as_ref()
                                                .and_then(|b| b.agent.as_ref().map(|a| a.provider.clone()))
                                                .unwrap_or_else(|| "shell".into()),
                                            cwd: blk.as_ref().map(|b| b.cwd.clone()).unwrap_or_default(),
                                            closed_at: now,
                                            expires_at: now + secs,
                                            undoable_for_secs: secs,
                                        };
                                        if let Some(b) = blk {
                                            let _ = st.pty.kill_block(&b.id);
                                            st.notify_roster();
                                        }
                                        st.store.push_undo_close(rec);
                                        let _ = try_send_json(
                                            &out_tx,
                                            &json!({
                                                "t": "undo_close_update",
                                                "seq": st.store.next_seq(),
                                                "entries": st.store.list_undo_close(),
                                            }),
                                        );
                                    }
                                    "restore" => {
                                        let undo_id = v["undo_id"].as_str().unwrap_or("");
                                        if let Some(rec) = st.store.take_undo_close(undo_id) {
                                            let _ = st
                                                .pty
                                                .create_block(CreateBlockOpts {
                                                    name: Some(rec.name),
                                                    session_id: None,
                                                    cwd: if rec.cwd.is_empty() { None } else { Some(rec.cwd) },
                                                    command: None,
                                                    size: None,
                                                    env: Vec::new(),
                                                    ephemeral: false,
                                                })
                                                .await;
                                            st.notify_roster();
                                            let _ = try_send_json(
                                                &out_tx,
                                                &json!({
                                                    "t": "undo_close_update",
                                                    "seq": st.store.next_seq(),
                                                    "entries": st.store.list_undo_close(),
                                                }),
                                            );
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            "sub" => {
                                let id = v["id"].as_str().unwrap_or("").to_string();
                                let sub_num = u16::try_from(v["sub_num"].as_u64().unwrap_or(0)).unwrap_or(0);
                                let node_ip = v["node_ip"].as_str().unwrap_or(&st.self_ip).to_string();
                                let name = v["name"].as_str().unwrap_or("").to_string();
                                let since_seq = v["since_seq"].as_u64().unwrap_or(0);
                                if id.is_empty() || name.is_empty() {
                                    continue;
                                }

                                // Cleanly evict any prior sub with same `id` OR same `sub_num` (prevents num_to_id desync!)
                                remove_sub(&st, &client_id, &id, &mut subs_by_id, &mut num_to_id);
                                if sub_num > 0 {
                                    if let Some(prev_id) = num_to_id.get(&sub_num).cloned() {
                                        remove_sub(&st, &client_id, &prev_id, &mut subs_by_id, &mut num_to_id);
                                    }
                                }

                                // Remote peer node? Bridge transparently over WS v3!
                                if !node_ip.is_empty() && node_ip != st.self_ip {
                                    let Some(peer) = st.cluster.get_peer(&node_ip) else {
                                        let _ = try_send_json(
                                            &out_tx,
                                            &json!({ "t": "err", "id": id, "error": format!("unknown remote node: {node_ip}") }),
                                        );
                                        continue;
                                    };
                                    let (peer_tx, task) = spawn_remote_sub_bridge(
                                        peer.ws_v3_url(),
                                        id.clone(),
                                        sub_num,
                                        node_ip,
                                        name,
                                        since_seq,
                                        out_tx.clone(),
                                    );
                                    if sub_num > 0 {
                                        num_to_id.insert(sub_num, id.clone());
                                    }
                                    subs_by_id.insert(
                                        id,
                                        WebSubEntry {
                                            sub_num,
                                            backend: SubBackend::Remote { peer_tx, task },
                                        },
                                    );
                                    continue;
                                }

                                let Some(block_id) = st.pty.resolve_block_id(&name) else {
                                    let _ = try_send_json(
                                        &out_tx,
                                        &json!({ "t": "err", "id": id, "error": format!("session not found: {name}") }),
                                    );
                                    continue;
                                };
                                let attach = match st.pty.attach(&block_id, since_seq) {
                                    Ok(a) => a,
                                    Err(e) => {
                                        let _ = try_send_json(&out_tx, &json!({ "t": "err", "id": id, "error": e.to_string() }));
                                        continue;
                                    }
                                };

                                let _ = try_send_json(
                                    &out_tx,
                                    &json!({
                                        "t": "geom",
                                        "id": id,
                                        "cols": attach.block.size.cols,
                                        "rows": attach.block.size.rows,
                                    }),
                                );

                                let mut init_seq = attach.block.seq;
                                if sub_num > 0 {
                                    if let Some((seq, delta)) = attach.resume_delta {
                                        init_seq = seq;
                                        let ack = serde_json::to_vec(&json!({
                                            "resumed": true,
                                            "cols": attach.block.size.cols,
                                            "rows": attach.block.size.rows,
                                        }))
                                        .unwrap_or_default();
                                        let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                                            FTYPE_TERM_RESUME_ACK,
                                            sub_num,
                                            seq,
                                            &ack,
                                        )));
                                        if !delta.is_empty() {
                                            let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                                                FTYPE_TERM_DATA,
                                                sub_num,
                                                seq,
                                                &delta,
                                            )));
                                        }
                                    } else if let Some(vp) = attach.viewport {
                                        init_seq = vp.seq;
                                        if attach.had_gap {
                                            let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                                                FTYPE_TERM_SEQ_GAP,
                                                sub_num,
                                                vp.seq,
                                                b"{}",
                                            )));
                                        }
                                        let sb_lines = st
                                            .pty
                                            .scrollback_slice(&block_id, None, 200)
                                            .map(|(_, _, l)| l)
                                            .unwrap_or_default();
                                        let snap = encode_ghostsnp_viewport(&vp, &sb_lines);
                                        let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                                            FTYPE_TERM_SNAPSHOT,
                                            sub_num,
                                            vp.seq,
                                            &snap,
                                        )));
                                    }
                                } else if let Some(vp) = attach.viewport {
                                    init_seq = vp.seq;
                                    let _ = try_send_json(
                                        &out_tx,
                                        &json!({
                                            "t": "prime",
                                            "id": id,
                                            "cols": vp.size.cols,
                                            "rows": vp.size.rows,
                                            "cx": vp.cursor.x,
                                            "cy": vp.cursor.y,
                                            "text": format!("\x1b[2J\x1b[H{}", vp.viewport_ansi),
                                            "seq": vp.seq,
                                        }),
                                    );
                                }

                                let paused = Arc::new(AtomicBool::new(false));
                                let last_sent_seq = Arc::new(AtomicU64::new(init_seq));
                                let task = spawn_local_pump(
                                    &st,
                                    id.clone(),
                                    sub_num,
                                    block_id.clone(),
                                    attach.rx,
                                    Arc::clone(&paused),
                                    Arc::clone(&last_sent_seq),
                                    apc_nonce,
                                    out_tx.clone(),
                                );

                                if sub_num > 0 {
                                    num_to_id.insert(sub_num, id.clone());
                                }
                                subs_by_id.insert(
                                    id,
                                    WebSubEntry {
                                        sub_num,
                                        backend: SubBackend::Local {
                                            block_id,
                                            paused,
                                            last_sent_seq,
                                            task,
                                        },
                                    },
                                );
                            }
                            "unsub" => {
                                let id = v["id"].as_str().unwrap_or("");
                                remove_sub(&st, &client_id, id, &mut subs_by_id, &mut num_to_id);
                            }
                            "term_pause" => {
                                let id = v["id"].as_str().unwrap_or("");
                                if let Some(entry) = subs_by_id.get(id) {
                                    match &entry.backend {
                                        SubBackend::Local { paused, .. } => {
                                            paused.store(true, Ordering::Relaxed);
                                        }
                                        SubBackend::Remote { peer_tx, .. } => {
                                            let _ = peer_tx.try_send(TungMsg::Text(txt));
                                        }
                                    }
                                }
                            }
                            "term_resume" => {
                                let id = v["id"].as_str().unwrap_or("").to_string();
                                let since_seq = v["since_seq"].as_u64().unwrap_or(0);
                                handle_resume_sub(&st, &id, since_seq, apc_nonce, &mut subs_by_id, &out_tx);
                            }
                            "in" | "term_input" => {
                                let id = v["id"].as_str().unwrap_or("");
                                let client_seq = v["client_seq"].as_u64().unwrap_or(0);
                                let raw_bytes = if let Some(b64) = v["data_b64"].as_str() {
                                    B64.decode(b64).unwrap_or_default()
                                } else {
                                    v["data"].as_str().unwrap_or("").as_bytes().to_vec()
                                };
                                if let Some(entry) = subs_by_id.get(id) {
                                    match &entry.backend {
                                        SubBackend::Local { block_id, .. } => {
                                            let res = st.pty.write_input(block_id, Bytes::from(raw_bytes));
                                            if client_seq > 0 {
                                                let _ = try_send_json(
                                                    &out_tx,
                                                    &json!({
                                                        "t": "term_input_ack",
                                                        "id": id,
                                                        "client_seq": client_seq,
                                                        "ok": res.is_ok(),
                                                        "error": res.err().map(|e| e.to_string()),
                                                    }),
                                                );
                                            }
                                        }
                                        SubBackend::Remote { peer_tx, .. } => {
                                            let _ = peer_tx.try_send(TungMsg::Text(txt));
                                        }
                                    }
                                } else if let Some(name) = v["name"].as_str() {
                                    if let Some(bid) = st.pty.resolve_block_id(name) {
                                        let _ = st.pty.write_input(&bid, Bytes::from(raw_bytes));
                                    }
                                }
                            }
                            "own_block" => {
                                let node_ip = v["node_ip"].as_str().unwrap_or(&st.self_ip);
                                let name = v["name"].as_str().unwrap_or("");
                                if node_ip != st.self_ip {
                                    // Forward to any remote sub matching this host
                                    for entry in subs_by_id.values() {
                                        if let SubBackend::Remote { peer_tx, .. } = &entry.backend {
                                            let _ = peer_tx.try_send(TungMsg::Text(txt.clone()));
                                        }
                                    }
                                    continue;
                                }
                                let action = match v["action"].as_str().unwrap_or("take") {
                                    "request" => ResizeLeaseAction::Request,
                                    "disown" => ResizeLeaseAction::Disown,
                                    _ => ResizeLeaseAction::Take,
                                };
                                let cols = u16::try_from(v["cols"].as_u64().unwrap_or(0)).unwrap_or(0);
                                let rows = u16::try_from(v["rows"].as_u64().unwrap_or(0)).unwrap_or(0);
                                let px_w = u16::try_from(v["pixel_w"].as_u64().unwrap_or(0)).unwrap_or(0);
                                let px_h = u16::try_from(v["pixel_h"].as_u64().unwrap_or(0)).unwrap_or(0);
                                let sz = if cols > 0 && rows > 0 {
                                    Some(PaneSize::clamped(cols, rows, px_w, px_h))
                                } else {
                                    None
                                };
                                if let Some(bid) = st.pty.resolve_block_id(name) {
                                    if action == ResizeLeaseAction::Disown {
                                        owned_blocks.remove(&bid);
                                    } else {
                                        owned_blocks.insert(bid.clone());
                                    }
                                    let _ = st.pty.own_block(&bid, &client_id, action, sz);
                                }
                            }
                            "resize" => {
                                let id = v["id"].as_str().unwrap_or("");
                                let cols = u16::try_from(v["cols"].as_u64().unwrap_or(0)).unwrap_or(0);
                                let rows = u16::try_from(v["rows"].as_u64().unwrap_or(0)).unwrap_or(0);
                                if cols > 0 && rows > 0 {
                                    if let Some(entry) = subs_by_id.get(id) {
                                        match &entry.backend {
                                            SubBackend::Local { block_id, .. } => {
                                                let sz = PaneSize::clamped(cols, rows, 0, 0);
                                                owned_blocks.insert(block_id.clone());
                                                let _ = st.pty.own_block(block_id, &client_id, ResizeLeaseAction::Take, Some(sz));
                                            }
                                            SubBackend::Remote { peer_tx, .. } => {
                                                let _ = peer_tx.try_send(TungMsg::Text(txt));
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        }
    }

    for (_, entry) in subs_by_id.drain() {
        entry.abort();
        if let SubBackend::Local { block_id, .. } = entry.backend {
            let _ = st
                .pty
                .own_block(&block_id, &client_id, ResizeLeaseAction::Disown, None);
        }
    }
    for bid in owned_blocks.drain() {
        let _ = st.pty.own_block(&bid, &client_id, ResizeLeaseAction::Disown, None);
    }
    roster_pusher.abort();
    writer.abort();
    let _ = build_local_roster_json; // keep import clean
}

fn remove_sub(
    st: &DaemonState,
    client_id: &str,
    id: &str,
    subs_by_id: &mut HashMap<String, WebSubEntry>,
    num_to_id: &mut HashMap<u16, String>,
) {
    if let Some(old) = subs_by_id.remove(id) {
        old.abort();
        if num_to_id.get(&old.sub_num).map(String::as_str) == Some(id) {
            num_to_id.remove(&old.sub_num);
        }
        if let SubBackend::Local { block_id, .. } = old.backend {
            let _ = st
                .pty
                .own_block(&block_id, client_id, ResizeLeaseAction::Disown, None);
        }
    }
}

/// Race-free `term_resume`: aborts old pump -> attaches from `since_seq` or `last_sent_seq`
/// -> sends `TERM_RESUME_ACK + delta` (or `SEQ_GAP + SNAPSHOT`) -> spawns fresh pump!
fn handle_resume_sub(
    st: &DaemonState,
    id: &str,
    explicit_since: u64,
    apc_nonce: u64,
    subs_by_id: &mut HashMap<String, WebSubEntry>,
    out_tx: &mpsc::Sender<Message>,
) {
    let Some(entry) = subs_by_id.get_mut(id) else {
        return;
    };
    let sub_num = entry.sub_num;
    match &mut entry.backend {
        SubBackend::Remote { peer_tx, .. } => {
            let _ = peer_tx.try_send(TungMsg::Text(
                json!({ "t": "term_resume", "id": id, "since_seq": explicit_since }).to_string(),
            ));
        }
        SubBackend::Local {
            block_id,
            paused,
            last_sent_seq,
            task,
        } => {
            // 1. Abort old pump FIRST so zero out-of-order frames can interleave!
            task.abort();
            paused.store(false, Ordering::Relaxed);
            let eff_since = if explicit_since > 0 {
                explicit_since
            } else {
                last_sent_seq.load(Ordering::Relaxed)
            };
            let Ok(att) = st.pty.attach(block_id, eff_since) else {
                return;
            };
            if sub_num > 0 {
                if let Some((seq, delta)) = att.resume_delta {
                    last_sent_seq.store(seq, Ordering::Relaxed);
                    let ack = serde_json::to_vec(&json!({
                        "resumed": true,
                        "cols": att.block.size.cols,
                        "rows": att.block.size.rows,
                    }))
                    .unwrap_or_default();
                    let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                        FTYPE_TERM_RESUME_ACK,
                        sub_num,
                        seq,
                        &ack,
                    )));
                    if !delta.is_empty() {
                        let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                            FTYPE_TERM_DATA,
                            sub_num,
                            seq,
                            &delta,
                        )));
                    }
                } else if let Some(vp) = att.viewport {
                    last_sent_seq.store(vp.seq, Ordering::Relaxed);
                    if att.had_gap {
                        let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                            FTYPE_TERM_SEQ_GAP,
                            sub_num,
                            vp.seq,
                            b"{}",
                        )));
                    }
                    let snap = encode_ghostsnp_viewport(&vp, &[]);
                    let _ = out_tx.try_send(Message::Binary(pack_v3_frame(
                        FTYPE_TERM_SNAPSHOT,
                        sub_num,
                        vp.seq,
                        &snap,
                    )));
                }
            }
            // 2. Spawn fresh pump from att.rx (no duplicate replay of paused events!)
            *task = spawn_local_pump(
                st,
                id.to_string(),
                sub_num,
                block_id.clone(),
                att.rx,
                Arc::clone(paused),
                Arc::clone(last_sent_seq),
                apc_nonce,
                out_tx.clone(),
            );
        }
    }
}

fn try_send_json(tx: &mpsc::Sender<Message>, val: &Value) -> bool {
    match serde_json::to_string(val) {
        Ok(s) => tx.try_send(Message::Text(s)).is_ok(),
        Err(_) => false,
    }
}
