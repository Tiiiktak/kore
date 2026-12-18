//! Full Workbench WebSocket v3 handler (`/ws?proto=3`) backed natively by Rust `PtyManager` + `kore-vt`.
//!
//! Speaks the exact 12-byte `!BBHQ` binary wire v3 contract (`[ver=1, ftype, sub_id, seq]`)
//! with synchronous uncompressed `GHOSTSNP\x01\x00` viewport-first TLV snapshots (<1ms TTFF),
//! zero-wipe `since_seq` `TERM_RESUME_ACK` delta resume (0ms tab switching), `term_pause`/`term_resume`,
//! `own_block` resize leases, and 1-RTT `session.bootstrap_ok` + live `roster_update` pushes.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket};
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use kore_proto::model::{mode_bits, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::wire::ResizeLeaseAction;
use kore_pty::BlockEvent;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::server::DaemonState;
use crate::web_api::{build_capabilities_json, build_roster_json};

const WIRE_VERSION: u8 = 1;
const FTYPE_TERM_DATA: u8 = 0x01;
const FTYPE_TERM_SNAPSHOT: u8 = 0x02;
const FTYPE_TERM_INPUT: u8 = 0x03;
const FTYPE_TERM_RESUME_ACK: u8 = 0x05;

const GHOSTSNP_MAGIC: &[u8; 10] = b"GHOSTSNP\x01\x00";
const GHOSTSNP_TAG_VIEWPORT: u8 = 1;
const GHOSTSNP_TAG_SCROLLBACK: u8 = 2;
const GHOSTSNP_TAG_MODES: u8 = 3;
const GHOSTSNP_TAG_FINISH: u8 = 6;

const SNAPSHOT_MODE_ALT_SCREEN: u8 = 1 << 0;
const SNAPSHOT_MODE_CURSOR_VISIBLE: u8 = 1 << 1;
const SNAPSHOT_MODE_MOUSE_ANY: u8 = 1 << 2;
const SNAPSHOT_MODE_BRACKETED_PASTE: u8 = 1 << 4;
const SNAPSHOT_MODE_CANONICAL_ECHO: u8 = 1 << 5;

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

/// Encode a synchronous uncompressed `GHOSTSNP\x01\x00` TLV snapshot for instant `<1ms` decode!
pub fn encode_ghostsnp_viewport(vp: &ViewportSnapshot, scrollback_tail: &[String]) -> Vec<u8> {
    let mut mode_byte: u8 = 0;
    if (vp.mode_bits & mode_bits::ALT_SCREEN) != 0 {
        mode_byte |= SNAPSHOT_MODE_ALT_SCREEN;
    }
    if vp.cursor.visible || (vp.mode_bits & mode_bits::CURSOR_VISIBLE) != 0 {
        mode_byte |= SNAPSHOT_MODE_CURSOR_VISIBLE;
    }
    if (vp.mode_bits & mode_bits::MOUSE_ANY) != 0 {
        mode_byte |= SNAPSHOT_MODE_MOUSE_ANY;
    }
    if (vp.mode_bits & mode_bits::BRACKETED_PASTE) != 0 {
        mode_byte |= SNAPSHOT_MODE_BRACKETED_PASTE;
    }
    if (vp.mode_bits & mode_bits::CANONICAL_ECHO) != 0 {
        mode_byte |= SNAPSHOT_MODE_CANONICAL_ECHO;
    }

    // Build visible viewport payload (prepend clear+home for clean xterm paint)
    let mut vp_bytes = Vec::with_capacity(vp.viewport_ansi.len() + 16);
    vp_bytes.extend_from_slice(b"\x1b[2J\x1b[H");
    vp_bytes.extend_from_slice(vp.viewport_ansi.as_bytes());

    // Include a compact recent scrollback tail ONLY if primary screen and total stays < 24 KiB
    let sb_bytes = if (vp.mode_bits & mode_bits::ALT_SCREEN) == 0 && !scrollback_tail.is_empty() {
        let joined = scrollback_tail.join("\r\n");
        if joined.len() <= 24 * 1024 {
            joined.into_bytes()
        } else {
            // Keep only the last ~20 KiB on clean line boundary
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
    out.put_u8(0); // uncompressed -> synchronous decodeSnapshotSync (<0.1ms)!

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

struct WebSubEntry {
    sub_num: u16,
    block_id: String,
    paused: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

pub async fn handle_workbench_ws(st: DaemonState, socket: WebSocket) {
    let client_id = format!("web_{}", &Uuid::new_v4().simple().to_string()[..12]);
    let reconnect_token = format!("rt_{}", &Uuid::new_v4().simple().to_string()[..16]);

    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();

    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if sink.send(msg).await.is_err() {
                break;
            }
        }
    });

    // Send v3 `hello` immediately on upgrade so client enters 1-RTT `session.bootstrap`
    send_json(
        &out_tx,
        &json!({
            "t": "hello",
            "protocol_version": 3,
            "client_id": client_id,
            "reconnect_token": reconnect_token,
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

    // Subscribe to live roster change notifications
    let mut roster_rx = st.roster_tx.subscribe();
    let roster_out_tx = out_tx.clone();
    let roster_st = st.clone();
    let roster_subscribed = Arc::new(AtomicBool::new(false));
    let roster_sub_flag = Arc::clone(&roster_subscribed);
    let roster_pusher = tokio::spawn(async move {
        let mut periodic = tokio::time::interval(std::time::Duration::from_secs(4));
        loop {
            tokio::select! {
                res = roster_rx.recv() => {
                    if matches!(res, Err(broadcast::error::RecvError::Closed)) {
                        break;
                    }
                    if roster_sub_flag.load(Ordering::Relaxed) {
                        let roster = build_roster_json(&roster_st);
                        send_json(&roster_out_tx, &json!({
                            "t": "roster_update",
                            "seq": roster_st.store.next_seq(),
                            "roster": roster,
                        }));
                    }
                }
                _ = periodic.tick() => {
                    if roster_sub_flag.load(Ordering::Relaxed) {
                        let roster = build_roster_json(&roster_st);
                        send_json(&roster_out_tx, &json!({
                            "t": "roster_update",
                            "seq": roster_st.store.next_seq(),
                            "roster": roster,
                        }));
                    }
                }
            }
        }
    });

    let mut subs_by_id: HashMap<String, WebSubEntry> = HashMap::new();
    let mut num_to_id: HashMap<u16, String> = HashMap::new();

    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Binary(raw) => {
                if raw.len() >= 12 && raw[0] == WIRE_VERSION {
                    let ftype = raw[1];
                    let sub_num = u16::from_be_bytes([raw[2], raw[3]]);
                    let payload = &raw[12..];
                    if ftype == FTYPE_TERM_INPUT {
                        if let Some(id) = num_to_id.get(&sub_num) {
                            if let Some(entry) = subs_by_id.get(id) {
                                let _ = st.pty.write_input(&entry.block_id, Bytes::copy_from_slice(payload));
                            }
                        }
                    }
                }
            }
            Message::Text(txt) => {
                let Ok(v) = serde_json::from_str::<Value>(&txt) else { continue };
                let t = v["t"].as_str().unwrap_or("");
                match t {
                    "ping" => {
                        let ts = v["ts"].as_u64().unwrap_or(0);
                        send_json(&out_tx, &json!({ "t": "pong", "ts": ts }));
                    }
                    "client_hello" => {
                        send_json(
                            &out_tx,
                            &json!({
                                "t": "welcome",
                                "protocol_version": 3,
                                "client_id": client_id,
                                "reconnect_token": reconnect_token,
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
                        send_json(
                            &out_tx,
                            &json!({
                                "t": "session.bootstrap_ok",
                                "req_id": req_id,
                                "seq": st.store.next_seq(),
                                "roster": build_roster_json(&st),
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
                        send_json(
                            &out_tx,
                            &json!({
                                "t": "roster_snapshot",
                                "seq": st.store.next_seq(),
                                "roster": build_roster_json(&st),
                            }),
                        );
                        send_json(
                            &out_tx,
                            &json!({
                                "t": "capabilities",
                                "seq": st.store.next_seq(),
                                "manifest": build_capabilities_json(&st),
                            }),
                        );
                    }
                    "sub" => {
                        let id = v["id"].as_str().unwrap_or("").to_string();
                        let sub_num = v["sub_num"].as_u64().unwrap_or(0) as u16;
                        let name = v["name"].as_str().unwrap_or("");
                        let since_seq = v["since_seq"].as_u64().unwrap_or(0);
                        if id.is_empty() || name.is_empty() {
                            continue;
                        }
                        if let Some(old) = subs_by_id.remove(&id) {
                            old.task.abort();
                            num_to_id.remove(&old.sub_num);
                        }
                        let Some(block_id) = st.pty.resolve_block_id(name) else {
                            send_json(&out_tx, &json!({ "t": "err", "id": id, "error": format!("session not found: {name}") }));
                            continue;
                        };
                        let attach = match st.pty.attach(&block_id, since_seq) {
                            Ok(a) => a,
                            Err(e) => {
                                send_json(&out_tx, &json!({ "t": "err", "id": id, "error": e.to_string() }));
                                continue;
                            }
                        };

                        // Announce authoritative geometry immediately
                        send_json(
                            &out_tx,
                            &json!({
                                "t": "geom",
                                "id": id,
                                "cols": attach.block.size.cols,
                                "rows": attach.block.size.rows,
                            }),
                        );

                        if sub_num > 0 {
                            if let Some((seq, delta)) = attach.resume_delta {
                                let ack = serde_json::to_vec(&json!({
                                    "resumed": true,
                                    "cols": attach.block.size.cols,
                                    "rows": attach.block.size.rows,
                                }))
                                .unwrap_or_default();
                                let _ = out_tx.send(Message::Binary(pack_v3_frame(
                                    FTYPE_TERM_RESUME_ACK,
                                    sub_num,
                                    seq,
                                    &ack,
                                )));
                                if !delta.is_empty() {
                                    let _ = out_tx.send(Message::Binary(pack_v3_frame(
                                        FTYPE_TERM_DATA,
                                        sub_num,
                                        seq,
                                        &delta,
                                    )));
                                }
                            } else if let Some(vp) = attach.viewport {
                                let sb_lines = st
                                    .pty
                                    .scrollback_slice(&block_id, None, 200)
                                    .map(|(_, _, l)| l)
                                    .unwrap_or_default();
                                let snap = encode_ghostsnp_viewport(&vp, &sb_lines);
                                let _ = out_tx.send(Message::Binary(pack_v3_frame(
                                    FTYPE_TERM_SNAPSHOT,
                                    sub_num,
                                    vp.seq,
                                    &snap,
                                )));
                            }
                        } else if let Some(vp) = attach.viewport {
                            send_json(
                                &out_tx,
                                &json!({
                                    "t": "prime",
                                    "id": id,
                                    "cols": vp.size.cols,
                                    "rows": vp.size.rows,
                                    "data": format!("\x1b[2J\x1b[H{}", vp.viewport_ansi),
                                    "seq": vp.seq,
                                }),
                            );
                        }

                        // Spawn live broadcast pump for this terminal subscription
                        let paused = Arc::new(AtomicBool::new(false));
                        let paused_c = Arc::clone(&paused);
                        let mut rx = attach.rx;
                        let tx = out_tx.clone();
                        let sub_id_str = id.clone();
                        let pty_c = Arc::clone(&st.pty);
                        let bid_c = block_id.clone();
                        let task = tokio::spawn(async move {
                            loop {
                                match rx.recv().await {
                                    Ok(BlockEvent::Data { seq, bytes }) => {
                                        if paused_c.load(Ordering::Relaxed) {
                                            continue;
                                        }
                                        if sub_num > 0 {
                                            let _ = tx.send(Message::Binary(pack_v3_frame(
                                                FTYPE_TERM_DATA,
                                                sub_num,
                                                seq,
                                                &bytes,
                                            )));
                                        } else {
                                            send_json(
                                                &tx,
                                                &json!({
                                                    "t": "out",
                                                    "id": sub_id_str,
                                                    "data": String::from_utf8_lossy(&bytes),
                                                    "seq": seq,
                                                }),
                                            );
                                        }
                                    }
                                    Ok(BlockEvent::Resized { size }) => {
                                        send_json(
                                            &tx,
                                            &json!({
                                                "t": "geom",
                                                "id": sub_id_str,
                                                "cols": size.cols,
                                                "rows": size.rows,
                                            }),
                                        );
                                    }
                                    Ok(BlockEvent::Exited { exit_code, .. }) => {
                                        send_json(
                                            &tx,
                                            &json!({
                                                "t": "end",
                                                "id": sub_id_str,
                                                "exit_code": exit_code,
                                            }),
                                        );
                                    }
                                    Ok(BlockEvent::Woken { .. }) => {}
                                    Err(broadcast::error::RecvError::Lagged(_)) => {
                                        if !paused_c.load(Ordering::Relaxed) && sub_num > 0 {
                                            if let Ok(att) = pty_c.attach(&bid_c, 0) {
                                                if let Some(vp) = att.viewport {
                                                    let snap = encode_ghostsnp_viewport(&vp, &[]);
                                                    let _ = tx.send(Message::Binary(pack_v3_frame(
                                                        FTYPE_TERM_SNAPSHOT,
                                                        sub_num,
                                                        vp.seq,
                                                        &snap,
                                                    )));
                                                }
                                            }
                                        }
                                    }
                                    Err(broadcast::error::RecvError::Closed) => break,
                                }
                            }
                        });

                        if sub_num > 0 {
                            num_to_id.insert(sub_num, id.clone());
                        }
                        subs_by_id.insert(
                            id,
                            WebSubEntry {
                                sub_num,
                                block_id,
                                paused,
                                task,
                            },
                        );
                    }
                    "unsub" => {
                        let id = v["id"].as_str().unwrap_or("");
                        if let Some(old) = subs_by_id.remove(id) {
                            old.task.abort();
                            num_to_id.remove(&old.sub_num);
                        }
                    }
                    "term_pause" => {
                        let id = v["id"].as_str().unwrap_or("");
                        if let Some(entry) = subs_by_id.get(id) {
                            entry.paused.store(true, Ordering::Relaxed);
                        }
                    }
                    "term_resume" => {
                        let id = v["id"].as_str().unwrap_or("");
                        let since_seq = v["since_seq"].as_u64().unwrap_or(0);
                        if let Some(entry) = subs_by_id.get(id) {
                            entry.paused.store(false, Ordering::Relaxed);
                            if entry.sub_num > 0 && since_seq > 0 {
                                if let Ok(att) = st.pty.attach(&entry.block_id, since_seq) {
                                    if let Some((seq, delta)) = att.resume_delta {
                                        let ack = serde_json::to_vec(&json!({
                                            "resumed": true,
                                            "cols": att.block.size.cols,
                                            "rows": att.block.size.rows,
                                        }))
                                        .unwrap_or_default();
                                        let _ = out_tx.send(Message::Binary(pack_v3_frame(
                                            FTYPE_TERM_RESUME_ACK,
                                            entry.sub_num,
                                            seq,
                                            &ack,
                                        )));
                                        if !delta.is_empty() {
                                            let _ = out_tx.send(Message::Binary(pack_v3_frame(
                                                FTYPE_TERM_DATA,
                                                entry.sub_num,
                                                seq,
                                                &delta,
                                            )));
                                        }
                                    } else if let Some(vp) = att.viewport {
                                        let snap = encode_ghostsnp_viewport(&vp, &[]);
                                        let _ = out_tx.send(Message::Binary(pack_v3_frame(
                                            FTYPE_TERM_SNAPSHOT,
                                            entry.sub_num,
                                            vp.seq,
                                            &snap,
                                        )));
                                    }
                                }
                            }
                        }
                    }
                    "in" | "term_input" => {
                        let id = v["id"].as_str().unwrap_or("");
                        let data = v["data"].as_str().unwrap_or("");
                        let target = subs_by_id
                            .get(id)
                            .map(|e| e.block_id.clone())
                            .or_else(|| v["name"].as_str().and_then(|n| st.pty.resolve_block_id(n)));
                        if let Some(bid) = target {
                            let _ = st.pty.write_input(&bid, Bytes::copy_from_slice(data.as_bytes()));
                        }
                    }
                    "own_block" => {
                        let name = v["name"].as_str().unwrap_or("");
                        let action = match v["action"].as_str().unwrap_or("take") {
                            "request" => ResizeLeaseAction::Request,
                            "disown" => ResizeLeaseAction::Disown,
                            _ => ResizeLeaseAction::Take,
                        };
                        let cols = v["cols"].as_u64().unwrap_or(0) as u16;
                        let rows = v["rows"].as_u64().unwrap_or(0) as u16;
                        let px_w = v["pixel_w"].as_u64().unwrap_or(0) as u16;
                        let px_h = v["pixel_h"].as_u64().unwrap_or(0) as u16;
                        let sz = if cols > 0 && rows > 0 {
                            Some(PaneSize::clamped(cols, rows, px_w, px_h))
                        } else {
                            None
                        };
                        if let Some(bid) = st.pty.resolve_block_id(name) {
                            let _ = st.pty.own_block(&bid, &client_id, action, sz);
                        }
                    }
                    "resize" => {
                        let id = v["id"].as_str().unwrap_or("");
                        let cols = v["cols"].as_u64().unwrap_or(0) as u16;
                        let rows = v["rows"].as_u64().unwrap_or(0) as u16;
                        if cols > 0 && rows > 0 {
                            let target = subs_by_id
                                .get(id)
                                .map(|e| e.block_id.clone())
                                .or_else(|| v["name"].as_str().and_then(|n| st.pty.resolve_block_id(n)));
                            if let Some(bid) = target {
                                let sz = PaneSize::clamped(cols, rows, 0, 0);
                                let _ = st.pty.own_block(&bid, &client_id, ResizeLeaseAction::Take, Some(sz));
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

    for (_, entry) in subs_by_id.drain() {
        entry.task.abort();
        let _ = st
            .pty
            .own_block(&entry.block_id, &client_id, ResizeLeaseAction::Disown, None);
    }
    roster_pusher.abort();
    writer.abort();
}

fn send_json(tx: &mpsc::UnboundedSender<Message>, val: &Value) {
    if let Ok(s) = serde_json::to_string(val) {
        let _ = tx.send(Message::Text(s));
    }
}
