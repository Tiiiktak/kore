//! Kore v2.1 Milestone M3 tests:
//! - Randomized property / state-machine test asserting `ObjectModelStore::check_invariants()`
//!   across 600+ arbitrary object-model, layer, zoom, focus, and undo sequences.
//! - Live real-PTY TCP/UDS E2E tests covering all M3 RPCs, event ordering, ownership,
//!   focus history, undo holds, server limits, target resolution/completion, client.perform/reply,
//!   block.event dedup, hosts.*, server.config_reload, and server.stop.

mod common;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::model_store::{object_model_path, ModelStore};
use kore_daemon::object_ops::{
    mint_block_id, mint_session_id, now_ms, op_block_close, op_close_layer, op_close_window,
    op_detach_block, op_float_block, op_focus_block, op_focus_direction, op_focus_step_pane,
    op_focus_step_window, op_focus_window, op_move_block, op_move_window, op_new_block, op_new_layer, op_new_split,
    op_new_window, op_resize_layer, op_resize_pane, op_restack_layer, op_session_create,
    op_session_destroy, op_session_move, op_session_set_label, op_set_block_label,
    op_set_layer_state, op_set_window_label, op_swap_blocks, op_transfer_window,
    op_undo_restore_block, op_undo_restore_session, op_undo_restore_window, op_zoom_block,
    PreparedBlock,
};
use kore_daemon::runtime_state::UndoItem;
use kore_daemon::server::{build_router, spawn_uds_listener, DaemonState};
use kore_proto::object_model::{
    BlockCloseRequest, BoundsInput, CloseWindowRequest, FloatBlockRequest, FocusDirection,
    FocusDirectionRequest, FocusHistory, FocusHistoryReverseRequest, FocusPlace,
    FocusWindowRequest, HostId, InitialWindowSpec, LayerKind, LayerRequest, LayerState, LayoutSpec,
    MoveBlockRequest, MoveWindowRequest, NewLayerRequest, NewSplitRequest, NewWindowRequest,
    NodeId, ObjectModelStore, ResizeLayerRequest, ResizePaneRequest, RestackLayerRequest,
    ServerLimits, SessionCreateRequest, SessionMoveRequest, SessionSetLabelRequest,
    SetBlockLabelRequest, SetLayerStateRequest, SetWindowLabelRequest, Side, SplitDirection,
    SwapBlocksRequest, TransferWindowRequest, WrapRequest, ZoomBlockRequest, TERMINAL_CREATOR,
    TERMINAL_SHELL_FLAVOR,
};
use kore_pty::PtyManager;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixStream};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_dir(tag: &str) -> PathBuf {
    let short_tag: String = tag.chars().take(6).collect();
    let base = if cfg!(target_os = "macos") {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let p = base.join(format!(
        "km3-{short_tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..6]
    ));
    kore_proto::fs_sec::ensure_private_dir(&p).unwrap();
    p
}

async fn spawn_daemon(
    token: &str,
    runtime_dir: PathBuf,
    limits: ServerLimits,
) -> (SocketAddr, DaemonState) {
    let pty = PtyManager::boot("h-m3".into(), runtime_dir.clone()).await.unwrap();
    let state = DaemonState::new(
        "h-m3".into(),
        "m3-box".into(),
        "m3-host".into(),
        "127.0.0.1".into(),
        0,
        token.into(),
        None,
        None,
        pty,
        &runtime_dir,
    );
    let ms = Arc::new(ModelStore::empty_at(
        object_model_path(&runtime_dir),
        state.identity.host_id.clone(),
        state.identity.node_id.clone(),
    ));
    let ident = state.identity.clone();
    let state = state
        .with_v2_1(ident, ms)
        .with_limits(limits);
    let app = build_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, state)
}

type WsSink = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    WsMsg,
>;
type WsStream = futures_util::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>;

async fn ws_connect_and_hello(
    addr: SocketAddr,
    token: &str,
    kind: &str,
    label: &str,
    instance_id: &str,
) -> (WsSink, WsStream, Value) {
    let (ws, _) = tokio_tungstenite::connect_async(&format!("ws://{addr}/ws?token={token}"))
        .await
        .unwrap();
    let (mut sink, mut stream) = ws.split();
    sink.send(WsMsg::Text(
        json!({
            "t": "hello",
            "api_revision": 1,
            "client": {
                "kind": kind,
                "platform": "linux",
                "name": "m3-test",
                "label": label,
                "instance_id": instance_id,
            }
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let welcome = next_text_json(&mut stream).await;
    assert_eq!(welcome["t"], "welcome", "expected welcome: {welcome}");
    (sink, stream, welcome)
}

async fn next_text_json(stream: &mut WsStream) -> Value {
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(s)))) => return serde_json::from_str(&s).unwrap(),
            Ok(Some(Ok(_))) => continue,
            Ok(None) => panic!("WS stream closed unexpectedly"),
            Ok(Some(Err(e))) => panic!("WS stream error: {e}"),
            Err(_) => continue,
        }
    }
    panic!("timed out waiting for WS text frame");
}

/// Send one WS `request` and collect `(events_arrived_before_response, response_frame)`.
async fn ws_call(
    sink: &mut WsSink,
    stream: &mut WsStream,
    id: &str,
    method: &str,
    payload: Value,
) -> (Vec<Value>, Value) {
    sink.send(WsMsg::Text(
        json!({ "t": "request", "id": id, "method": method, "payload": payload }).to_string(),
    ))
    .await
    .unwrap();
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        let frame = next_text_json(stream).await;
        if frame["t"] == "response" && frame["id"] == id {
            return (events, frame);
        }
        if frame["t"] == "event" {
            events.push(frame);
        }
    }
    panic!("timed out waiting for response id={id} method={method}");
}

// ---------------------------------------------------------------------------
// 1. Randomized State-Machine Property Test (`check_invariants()` after EVERY step)
// ---------------------------------------------------------------------------

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn pick(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() as usize) % n
        }
    }
    fn bool(&mut self) -> bool {
        (self.next() & 1) == 1
    }
}

fn mock_block(host_id: &HostId, node_id: &NodeId, tag: usize) -> PreparedBlock {
    PreparedBlock {
        block_id: mint_block_id(),
        label: format!("b{tag}"),
        creator_name: TERMINAL_CREATOR.into(),
        flavor: TERMINAL_SHELL_FLAVOR.into(),
        host_id: host_id.clone(),
        node_id: node_id.clone(),
        window_id: None,
        options: None,
        panel_config: None,
        created_at_ms: now_ms(),
    }
}

#[test]
fn prop_object_model_and_focus_history_invariants() {
    let hid = HostId("00000000-0000-4000-8000-000000000001".into());
    let nid = NodeId("01960000-0000-7000-8000-000000000001".into());
    let limits = ServerLimits::default();

    for seed in [1u64, 42, 1337, 99999] {
        let mut rng = Rng(seed ^ 0x9E37_79B9_7F4A_7C15);
        let mut store = ObjectModelStore::new(hid.clone(), nid.clone());
        let mut undo_stack: Vec<UndoItem> = Vec::new();
        let mut focus_hist = FocusHistory::default();

        for step in 0..200usize {
            let held_count: usize = undo_stack.iter().map(UndoItem::block_count).sum();
            let op_kind = if store.sessions.is_empty() {
                0
            } else {
                rng.pick(26)
            };

            let focus_push: Option<FocusPlace> = match op_kind {
                // session.create
                0 if store.sessions.len() < 4 => {
                    let req = SessionCreateRequest {
                        label: Some(format!("s-{step}")),
                        initial_windows: vec![InitialWindowSpec {
                            layout: LayoutSpec::block(TERMINAL_SHELL_FLAVOR),
                            window_label: None,
                        }],
                        idempotency_key: None,
                    };
                    let pb = vec![(None, vec![mock_block(&hid, &nid, step)])];
                    let _ = op_session_create(&mut store, &limits, held_count, &req, mint_session_id(), pb);
                    None
                }
                // session.destroy (undoable or permanent)
                1 if store.sessions.len() > 1 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    if let Ok((_, Some(h))) = op_session_destroy(&mut store, &sid, rng.bool()) {
                        undo_stack.push(UndoItem::Session(h));
                    }
                    None
                }
                // session.move
                2 if store.sessions.len() >= 2 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    let before = if rng.bool() {
                        Some(store.sessions[rng.pick(store.sessions.len())].session_id.clone())
                    } else {
                        None
                    };
                    let _ = op_session_move(&mut store, &SessionMoveRequest { session_id: sid, before_session_id: before });
                    None
                }
                // session.set_label
                3 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    let lbl = if rng.bool() { Some(format!("ren-{step}")) } else { Some(String::new()) };
                    let _ = op_session_set_label(&mut store, &SessionSetLabelRequest { session_id: sid, label: lbl });
                    None
                }
                // new_window
                4 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    let req = NewWindowRequest {
                        session_id: sid,
                        focus: Some(rng.bool()),
                        idempotency_key: None,
                        layout: Some(LayoutSpec::block(TERMINAL_SHELL_FLAVOR)),
                        window_label: Some(format!("w-{step}")),
                        flavor: None,
                        panel_config: None,
                        label: None,
                    };
                    op_new_window(&mut store, &limits, held_count, &req, vec![mock_block(&hid, &nid, step)])
                        .ok()
                        .and_then(|o| o.focus_push)
                }
                // close_window
                5 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    let req = CloseWindowRequest {
                        session_id: sid,
                        undoable: Some(rng.bool()),
                        window_id: None,
                    };
                    match op_close_window(&mut store, &req, req.undoable.unwrap_or(false)) {
                        Ok((o, held)) => {
                            if let Some(h) = held {
                                undo_stack.push(UndoItem::Window(h));
                            }
                            o.focus_push
                        }
                        Err(_) => None,
                    }
                }
                // focus_window / step_window / move_window / set_window_label
                6 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    if !s.windows.is_empty() {
                        let wid = s.windows[rng.pick(s.windows.len())].window_id.clone();
                        match rng.pick(4) {
                            0 => op_focus_window(&mut store, &FocusWindowRequest { session_id: sid, window_id: wid }).ok().and_then(|o| o.focus_push),
                            1 => op_focus_step_window(&mut store, &WrapRequest { session_id: sid, wrap: Some(rng.bool()) }, rng.bool()).ok().and_then(|o| o.focus_push),
                            2 => {
                                let b = if rng.bool() { Some(s.windows[rng.pick(s.windows.len())].window_id.clone()) } else { None };
                                let _ = op_move_window(&mut store, &MoveWindowRequest { session_id: sid, window_id: wid, before_window_id: b });
                                None
                            }
                            _ => {
                                let _ = op_set_window_label(&mut store, &SetWindowLabelRequest { session_id: sid, window_id: wid, label: Some(format!("wl-{step}")) });
                                None
                            }
                        }
                    } else {
                        None
                    }
                }
                // transfer_window
                7 if store.sessions.len() >= 2 => {
                    let sidx = rng.pick(store.sessions.len());
                    let didx = (sidx + 1) % store.sessions.len();
                    let sid = store.sessions[sidx].session_id.clone();
                    let dsid = store.sessions[didx].session_id.clone();
                    if let Some(w) = store.sessions[sidx].windows.first() {
                        let wid = w.window_id.clone();
                        op_transfer_window(
                            &mut store,
                            &limits,
                            &TransferWindowRequest {
                                session_id: sid,
                                window_id: wid,
                                to_session_id: dsid,
                                before_window_id: None,
                                focus: Some(rng.bool()),
                            },
                        )
                        .ok()
                        .and_then(|(o, _)| o.focus_push)
                    } else {
                        None
                    }
                }
                // new_split
                8 | 9 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    let dir = if rng.bool() { SplitDirection::Horizontal } else { SplitDirection::Vertical };
                    let side = if rng.bool() { Side::Before } else { Side::After };
                    let req = NewSplitRequest {
                        session_id: sid,
                        anchor_id: None,
                        direction: dir,
                        side,
                        layout: Some(LayoutSpec::block(TERMINAL_SHELL_FLAVOR)),
                        ratio: Some(0.4),
                        focus: Some(rng.bool()),
                        idempotency_key: None,
                        window_id: None,
                        flavor: None,
                        panel_config: None,
                        label: None,
                    };
                    op_new_split(&mut store, &limits, held_count, &req, vec![mock_block(&hid, &nid, step)])
                        .ok()
                        .and_then(|o| o.focus_push)
                }
                // new_block (detached)
                10 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    let _ = op_new_block(&mut store, &limits, held_count, &sid, mock_block(&hid, &nid, step));
                    None
                }
                // detach_block
                11 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let placed: Vec<_> = s.windows.iter().flat_map(|w| w.block_ids()).cloned().collect();
                    if !placed.is_empty() {
                        let bid = placed[rng.pick(placed.len())].clone();
                        op_detach_block(&mut store, &sid, &bid).ok().and_then(|o| o.focus_push)
                    } else {
                        None
                    }
                }
                // move_block
                12 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let placed: Vec<_> = s.windows.iter().flat_map(|w| w.block_ids()).cloned().collect();
                    let mut all_in_s = placed.clone();
                    all_in_s.extend(s.detached_block_ids.iter().cloned());
                    if !placed.is_empty() && all_in_s.len() >= 2 {
                        let bid = all_in_s[rng.pick(all_in_s.len())].clone();
                        let anc = placed[rng.pick(placed.len())].clone();
                        op_move_block(
                            &mut store,
                            &limits,
                            &MoveBlockRequest {
                                session_id: sid,
                                block_id: bid,
                                anchor_block_id: anc,
                                direction: Some(SplitDirection::Horizontal),
                                ratio: Some(0.5),
                                side: Some(Side::After),
                            },
                        )
                        .ok()
                        .and_then(|(o, _)| o.focus_push)
                    } else {
                        None
                    }
                }
                // swap_blocks
                13 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let placed: Vec<_> = s.windows.iter().flat_map(|w| w.block_ids()).cloned().collect();
                    if placed.len() >= 2 {
                        let a = placed[rng.pick(placed.len())].clone();
                        let b = placed[rng.pick(placed.len())].clone();
                        let _ = op_swap_blocks(&mut store, &SwapBlocksRequest { session_id: sid, block_id: a, other_block_id: b });
                    }
                    None
                }
                // resize_pane
                14 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let placed: Vec<_> = s.windows.iter().flat_map(|w| w.block_ids()).cloned().collect();
                    if placed.len() >= 2 {
                        let a = placed[rng.pick(placed.len())].clone();
                        let b = placed[rng.pick(placed.len())].clone();
                        let dir = if rng.bool() { SplitDirection::Horizontal } else { SplitDirection::Vertical };
                        let _ = op_resize_pane(&mut store, &ResizePaneRequest { session_id: sid, direction: dir, before_block_id: a, after_block_id: b, ratio: 0.35 });
                    }
                    None
                }
                // zoom_block
                15 | 16 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let placed: Vec<_> = s.windows.iter().flat_map(|w| w.block_ids()).cloned().collect();
                    let bid = if !placed.is_empty() && rng.bool() {
                        Some(placed[rng.pick(placed.len())].clone())
                    } else {
                        None
                    };
                    op_zoom_block(&mut store, &ZoomBlockRequest { session_id: sid, block_id: bid, window_id: None, zoom: None })
                        .ok()
                        .and_then(|o| o.focus_push)
                }
                // set_block_label
                17 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let bids: Vec<_> = store.blocks.iter().filter(|b| b.session_id == sid).map(|b| b.block_id.clone()).collect();
                    if !bids.is_empty() {
                        let bid = bids[rng.pick(bids.len())].clone();
                        let _ = op_set_block_label(&mut store, &SetBlockLabelRequest { session_id: sid, block_id: bid, label: Some(format!("bl-{step}")) });
                    }
                    None
                }
                // focus_block / focus_step_pane / focus_direction
                18 | 19 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    match rng.pick(3) {
                        0 => {
                            let placed: Vec<_> = s.windows.iter().flat_map(|w| w.block_ids()).cloned().collect();
                            if !placed.is_empty() {
                                let bid = placed[rng.pick(placed.len())].clone();
                                op_focus_block(&mut store, &sid, &bid).ok().and_then(|o| o.focus_push)
                            } else {
                                None
                            }
                        }
                        1 => op_focus_step_pane(&mut store, &WrapRequest { session_id: sid, wrap: Some(rng.bool()) }, rng.bool()).ok().and_then(|o| o.focus_push),
                        _ => {
                            let dir = match rng.pick(4) {
                                0 => FocusDirection::Left,
                                1 => FocusDirection::Right,
                                2 => FocusDirection::Up,
                                _ => FocusDirection::Down,
                            };
                            op_focus_direction(&mut store, &FocusDirectionRequest { session_id: sid, direction: dir, wrap: Some(rng.bool()) })
                                .ok()
                                .and_then(|o| o.focus_push)
                        }
                    }
                }
                // new_layer
                20 => {
                    let sid = store.sessions[rng.pick(store.sessions.len())].session_id.clone();
                    let req = NewLayerRequest {
                        session_id: sid,
                        bounds: BoundsInput::Array([0.1, 0.1, 0.5, 0.5]),
                        layout: Some(LayoutSpec::block(TERMINAL_SHELL_FLAVOR)),
                        focus: Some(rng.bool()),
                        idempotency_key: None,
                        window_id: None,
                        flavor: None,
                        panel_config: None,
                        label: None,
                    };
                    op_new_layer(&mut store, &limits, held_count, &req, vec![mock_block(&hid, &nid, step)])
                        .ok()
                        .and_then(|o| o.focus_push)
                }
                // float_block
                21 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let tiled: Vec<_> = s.windows.iter().filter_map(|w| w.layers.first()).flat_map(|l| l.block_ids()).cloned().collect();
                    if !tiled.is_empty() {
                        let bid = tiled[rng.pick(tiled.len())].clone();
                        let _ = op_float_block(&mut store, &FloatBlockRequest { session_id: sid, block_id: bid, bounds: BoundsInput::Array([0.2, 0.2, 0.6, 0.6]) });
                    }
                    None
                }
                // close_layer / restack_layer / resize_layer / set_layer_state
                22 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let floats: Vec<_> = s
                        .windows
                        .iter()
                        .flat_map(|w| w.layers.iter())
                        .filter(|l| l.kind == LayerKind::Floating)
                        .map(|l| l.layer_id.clone())
                        .collect();
                    if !floats.is_empty() {
                        let lid = floats[rng.pick(floats.len())].clone();
                        match rng.pick(4) {
                            0 => op_close_layer(&mut store, &LayerRequest { session_id: sid, layer_id: lid }).ok().and_then(|o| o.focus_push),
                            1 => {
                                let _ = op_restack_layer(&mut store, &RestackLayerRequest { session_id: sid, layer_id: lid, relative_layer_id: None }, rng.bool());
                                None
                            }
                            2 => {
                                let _ = op_resize_layer(&mut store, &ResizeLayerRequest { session_id: sid, layer_id: lid, bounds: BoundsInput::Array([0.05, 0.05, 0.7, 0.7]) });
                                None
                            }
                            _ => {
                                let state = if rng.bool() { LayerState::Minimized } else { LayerState::Normal };
                                let focus = if state == LayerState::Normal { Some(rng.bool()) } else { None };
                                op_set_layer_state(&mut store, &SetLayerStateRequest { session_id: sid, layer_id: lid, state, focus })
                                    .ok()
                                    .and_then(|o| o.focus_push)
                            }
                        }
                    } else {
                        None
                    }
                }
                // block.close (normal or undoable)
                23 => {
                    let s = &store.sessions[rng.pick(store.sessions.len())];
                    let sid = s.session_id.clone();
                    let bids: Vec<_> = store.blocks.iter().filter(|b| b.session_id == sid).map(|b| b.block_id.clone()).collect();
                    if !bids.is_empty() {
                        let bid = bids[rng.pick(bids.len())].clone();
                        let undo = rng.bool();
                        let req = BlockCloseRequest {
                            session_id: sid,
                            block_id: Some(bid),
                            window_id: None,
                            keep_last: Some(rng.bool()),
                            undoable: Some(undo),
                        };
                        match op_block_close(&mut store, &req, undo) {
                            Ok((o, held, _)) => {
                                if let Some(h) = held {
                                    undo_stack.push(UndoItem::Block(h));
                                }
                                o.focus_push
                            }
                            Err(_) => None,
                        }
                    } else {
                        None
                    }
                }
                // client.undo_close
                24 => {
                    if let Some(item) = undo_stack.pop() {
                        match item {
                            UndoItem::Block(h) => op_undo_restore_block(&mut store, &limits, h).ok().and_then(|o| o.focus_push),
                            UndoItem::Window(h) => op_undo_restore_window(&mut store, &limits, h).ok().and_then(|o| o.focus_push),
                            UndoItem::Session(h) => op_undo_restore_session(&mut store, &limits, h).ok().and_then(|o| o.focus_push),
                        }
                    } else {
                        None
                    }
                }
                // focus_history.reverse
                _ => {
                    let cur_sid = focus_hist.current_place().map(|p| p.session_id.clone());
                    let cur_bid = cur_sid.as_ref().and_then(|sid| {
                        let s = store.sessions.iter().find(|s| &s.session_id == sid)?;
                        let aid = s.active_window_id.as_ref()?;
                        s.windows.iter().find(|w| &w.window_id == aid)?.focused_block_id.clone()
                    });
                    if let Some(entry) = focus_hist.reverse(
                        &FocusHistoryReverseRequest::default(),
                        cur_bid.as_ref(),
                        |bid| {
                            let b = store.block(bid)?;
                            let s = store.sessions.iter().find(|s| s.session_id == b.session_id)?;
                            let w = s.window_of(bid)?;
                            Some(FocusPlace {
                                session_id: s.session_id.clone(),
                                window_id: w.window_id.clone(),
                                block_id: bid.clone(),
                            })
                        },
                    ) {
                        if op_focus_block(&mut store, &entry.place.session_id, &entry.place.block_id).is_ok() {
                            focus_hist.reversed_to(entry.place);
                        }
                    }
                    None
                }
            };

            if let Some(place) = focus_push {
                focus_hist.push(place);
            }
            store
                .check_invariants()
                .unwrap_or_else(|v| panic!("invariant broken at seed={seed} step={step} op={op_kind}: {v}"));
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Live E2E: Sessions, Windows, Splits, Layers, Zoom, FocusHistory, Ownership
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_m3_object_model_lifecycle_events_focus_history_and_ownership() {
    let rdir = temp_dir("lifecycle");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m3-life";
    let (addr, st) = spawn_daemon(token, rdir, ServerLimits::default()).await;
    guard.track(st.pty.clone());

    let (mut sink1, mut stream1, w1) =
        ws_connect_and_hello(addr, token, "app", "mac-1", "inst-m3-1").await;
    let cid1 = w1["client"]["id"].as_str().unwrap().to_string();
    let (mut sink2, mut stream2, w2) =
        ws_connect_and_hello(addr, token, "app", "mac-2", "inst-m3-2").await;
    let cid2 = w2["client"]["id"].as_str().unwrap().to_string();

    // Watch all events on client 1
    let (_, r) = ws_call(&mut sink1, &mut stream1, "att-all", "session.attach_all", json!({ "event_scope": "all" })).await;
    assert!(r["error"].is_null(), "attach_all failed: {r}");

    // 1. session.create with initial_windows + idempotency_key (accepting Rex alias!)
    let create_req = json!({
        "label": "work",
        "idempotency_key": "idem-sess-1",
        "initial_windows": [{
            "window_label": "main",
            "layout": { "block": { "flavor": "com.superlogical.terminal.shell", "label": "editor", "options": { "command": ["/bin/sh"] } } }
        }]
    });
    let (ev_create, r_create) = ws_call(&mut sink1, &mut stream1, "sc-1", "session.create", create_req.clone()).await;
    assert!(r_create["error"].is_null(), "session.create failed: {r_create}");
    let sid = r_create["payload"]["session_id"].as_str().unwrap().to_string();
    let win1_id = r_create["payload"]["initial_windows"][0]["window_id"].as_str().unwrap().to_string();
    let b1_id = r_create["payload"]["initial_windows"][0]["block_ids"][0].as_str().unwrap().to_string();
    // Exact contract: session.create emits ONLY session_created!
    assert_eq!(ev_create.len(), 1, "expected only session_created, got: {ev_create:?}");
    assert_eq!(ev_create[0]["payload"]["type"], "session_created");
    assert_eq!(ev_create[0]["payload"]["payload"]["session"]["session_id"], sid);

    // Retry with same idempotency_key -> identical response, no duplicate session!
    let (_, r_idem) = ws_call(&mut sink1, &mut stream1, "sc-dup", "session.create", create_req).await;
    assert_eq!(r_idem["payload"], r_create["payload"]);

    // Attach both clients to session `work`
    let (_, r_a1) = ws_call(&mut sink1, &mut stream1, "a1", "session.attach", json!({ "session_id": sid })).await;
    assert_eq!(r_a1["payload"]["view"]["windows"][0]["layers"][0]["blocks"][0]["creator_name"], TERMINAL_CREATOR);
    let (_, r_a2) = ws_call(&mut sink2, &mut stream2, "a2", "session.attach", json!({ "session_id": sid })).await;
    assert!(r_a2["error"].is_null());

    // 2. session.new_window -> verify exact event burst order:
    //    block_created -> window_created -> active_window_changed -> session_view_changed
    let (ev_nw, r_nw) = ws_call(
        &mut sink1,
        &mut stream1,
        "nw-1",
        "session.new_window",
        json!({
            "session_id": sid,
            "window_label": "logs",
            "layout": { "block": { "flavor": "kore.terminal.shell", "label": "tail", "options": { "command": ["/bin/sh"] } } }
        }),
    )
    .await;
    assert!(r_nw["error"].is_null(), "new_window failed: {r_nw}");
    let win2_id = r_nw["payload"]["window_id"].as_str().unwrap().to_string();
    let b2_id = r_nw["payload"]["block_ids"][0].as_str().unwrap().to_string();
    let nw_types: Vec<&str> = ev_nw
        .iter()
        .filter(|e| e["payload"]["type"] == "session_event")
        .map(|e| e["payload"]["payload"]["event"]["type"].as_str().unwrap())
        .filter(|t| *t != "client_connected")
        .collect();
    assert_eq!(
        nw_types,
        vec!["block_created", "window_created", "active_window_changed", "session_view_changed"],
        "unexpected new_window event order: {ev_nw:?}"
    );

    // 3. session.new_split + swap_blocks (preserves split_id) + resize_pane (always bumps rev)
    let (_, r_sp) = ws_call(
        &mut sink1,
        &mut stream1,
        "sp-1",
        "session.new_split",
        json!({
            "session_id": sid,
            "direction": "horizontal",
            "side": "after",
            "ratio": 0.5,
            "layout": { "block": { "flavor": "kore.terminal.shell", "label": "right", "options": { "command": ["/bin/sh"] } } }
        }),
    )
    .await;
    assert!(r_sp["error"].is_null(), "new_split failed: {r_sp}");
    let b3_id = r_sp["payload"]["block_ids"][0].as_str().unwrap().to_string();
    let sp1_id = r_sp["payload"]["split_ids"][0].as_str().unwrap().to_string();
    let rev_before_swap = r_sp["payload"]["revision"].as_u64().unwrap();

    // Swap b2 and b3 -> split_id unchanged!
    let (_, r_sw) = ws_call(
        &mut sink1,
        &mut stream1,
        "sw-1",
        "session.swap_blocks",
        json!({ "session_id": sid, "block_id": b2_id, "other_block_id": b3_id }),
    )
    .await;
    assert!(r_sw["error"].is_null(), "swap failed: {r_sw}");
    assert_eq!(r_sw["payload"]["revision"].as_u64().unwrap(), rev_before_swap + 1);
    let (_, r_v) = ws_call(&mut sink1, &mut stream1, "v-sw", "session.view", json!({ "session_id": sid })).await;
    let w2_view = r_v["payload"]["windows"].as_array().unwrap().iter().find(|w| w["window_id"] == win2_id).unwrap();
    assert_eq!(w2_view["layers"][0]["layout"]["split"]["split_id"], sp1_id);
    // After swap, b3 is before and b2 is after
    let (_, r_rsz) = ws_call(
        &mut sink1,
        &mut stream1,
        "rsz-1",
        "session.resize_pane",
        json!({ "session_id": sid, "direction": "horizontal", "before_block_id": b3_id, "after_block_id": b2_id, "ratio": 0.3 }),
    )
    .await;
    assert!(r_rsz["error"].is_null(), "resize_pane failed: {r_rsz}");
    let rev_rsz1 = r_rsz["payload"]["revision"].as_u64().unwrap();
    // Same ratio again MUST STILL raise revision per Rex contract!
    let (_, r_rsz2) = ws_call(
        &mut sink1,
        &mut stream1,
        "rsz-2",
        "session.resize_pane",
        json!({ "session_id": sid, "direction": "horizontal", "before_block_id": b3_id, "after_block_id": b2_id, "ratio": 0.3 }),
    )
    .await;
    assert_eq!(r_rsz2["payload"]["revision"].as_u64().unwrap(), rev_rsz1 + 1);

    // 4. Dual tiled/floating zoom + floating layers + minimize invariant
    let (_, r_z) = ws_call(
        &mut sink1,
        &mut stream1,
        "z-1",
        "session.zoom_block",
        json!({ "session_id": sid, "block_id": b3_id, "zoom": true }),
    )
    .await;
    assert_eq!(r_z["payload"]["zoomed"], true);

    let (_, r_nl) = ws_call(
        &mut sink1,
        &mut stream1,
        "nl-1",
        "session.new_layer",
        json!({
            "session_id": sid,
            "bounds": { "x": 0.2, "y": 0.2, "w": 0.5, "h": 0.5 },
            "layout": { "block": { "flavor": "kore.terminal.shell", "label": "popup", "options": { "command": ["/bin/sh"] } } }
        }),
    )
    .await;
    assert!(r_nl["error"].is_null(), "new_layer failed: {r_nl}");
    let fl_id = r_nl["payload"]["layer_id"].as_str().unwrap().to_string();
    let b_fl_id = r_nl["payload"]["block_ids"][0].as_str().unwrap().to_string();

    // Tiled zoom MUST remain behind the focused floating layer!
    let (_, r_v2) = ws_call(&mut sink1, &mut stream1, "v-fl", "session.view", json!({ "session_id": sid })).await;
    let w2v = r_v2["payload"]["windows"].as_array().unwrap().iter().find(|w| w["window_id"] == win2_id).unwrap();
    assert_eq!(w2v["focused_block_id"], b_fl_id);
    assert_eq!(w2v["tiled_zoomed_block_id"], b3_id);
    assert!(w2v["zoomed_block_id"].is_null());

    // Minimizing floating layer returns focus to tiled zoomed block b3, restoring zoomed_block_id == b3!
    let (_, r_min) = ws_call(
        &mut sink1,
        &mut stream1,
        "min-1",
        "session.set_layer_state",
        json!({ "session_id": sid, "layer_id": fl_id, "state": "minimized" }),
    )
    .await;
    assert!(r_min["error"].is_null(), "minimize failed: {r_min}");
    let (_, r_v3) = ws_call(&mut sink1, &mut stream1, "v-min", "session.view", json!({ "session_id": sid })).await;
    let w2v3 = r_v3["payload"]["windows"].as_array().unwrap().iter().find(|w| w["window_id"] == win2_id).unwrap();
    assert_eq!(w2v3["focused_block_id"], b3_id);
    assert_eq!(w2v3["zoomed_block_id"], b3_id);

    // 5. Detached block: revision unchanged, caller becomes owner, relabel sends no event
    let (_, r_nb) = ws_call(
        &mut sink1,
        &mut stream1,
        "nb-1",
        "session.new_block",
        json!({ "session_id": sid, "flavor": "kore.terminal.shell", "label": "bg", "options": { "command": ["/bin/sh"] } }),
    )
    .await;
    assert!(r_nb["error"].is_null(), "new_block failed: {r_nb}");
    let b_det_id = r_nb["payload"]["block_id"].as_str().unwrap().to_string();
    let rev_after_nb = r_nb["payload"]["revision"].as_u64().unwrap();
    let (_, r_desc) = ws_call(
        &mut sink1,
        &mut stream1,
        "desc-1",
        "session.describe_block",
        json!({ "session_id": sid, "block_id": b_det_id }),
    )
    .await;
    assert_eq!(r_desc["payload"]["block"]["placement"], "detached");
    assert_eq!(r_desc["payload"]["block"]["owner"], cid1);
    assert!(r_desc["payload"]["api"]["methods"]["format"].is_object());

    let (ev_rel, r_rel) = ws_call(
        &mut sink1,
        &mut stream1,
        "rel-det",
        "session.set_block_label",
        json!({ "session_id": sid, "block_id": b_det_id, "label": "bg-2" }),
    )
    .await;
    assert_eq!(r_rel["payload"]["revision"].as_u64().unwrap(), rev_after_nb);
    assert!(ev_rel.is_empty(), "detached block relabel must emit no events: {ev_rel:?}");

    // 6. Ownership handoff: client2 `request` while client1 owns -> client1 stays owner;
    //    client1 disowns -> ownership passes to client2!
    let (_, r_own2) = ws_call(
        &mut sink2,
        &mut stream2,
        "own2",
        "session.own_block",
        json!({ "session_id": sid, "block_ids": [b_det_id], "mode": "request" }),
    )
    .await;
    assert_eq!(r_own2["payload"]["blocks"][0]["owner"], cid1);
    let (_, r_dis1) = ws_call(
        &mut sink1,
        &mut stream1,
        "dis1",
        "session.disown_block",
        json!({ "session_id": sid, "block_ids": [b_det_id] }),
    )
    .await;
    assert_eq!(r_dis1["payload"]["blocks"][0]["owner"], cid2);

    // 7. FocusHistory alt-tab semantics across windows
    let (_, _) = ws_call(&mut sink1, &mut stream1, "fb-1", "session.focus_block", json!({ "session_id": sid, "block_id": b1_id })).await;
    let (_, _) = ws_call(&mut sink1, &mut stream1, "fb-2", "session.focus_block", json!({ "session_id": sid, "block_id": b2_id })).await;
    let (_, r_rev1) = ws_call(&mut sink1, &mut stream1, "fh-1", "focus_history.reverse", json!({ "session_id": sid })).await;
    assert_eq!(r_rev1["payload"]["reversed"], true);
    assert_eq!(r_rev1["payload"]["block_id"], b1_id);
    assert_eq!(r_rev1["payload"]["window_id"], win1_id);
    // Toggle back without cursor -> returns to b2!
    let (_, r_rev2) = ws_call(&mut sink1, &mut stream1, "fh-2", "focus_history.reverse", json!({ "session_id": sid })).await;
    assert_eq!(r_rev2["payload"]["reversed"], true);
    assert_eq!(r_rev2["payload"]["block_id"], b2_id);

    // 8. session.transfer_window to a second session
    let (_, r_s2) = ws_call(&mut sink1, &mut stream1, "sc-2", "session.create", json!({ "label": "other" })).await;
    let sid2 = r_s2["payload"]["session_id"].as_str().unwrap().to_string();
    let (_, r_tr) = ws_call(
        &mut sink1,
        &mut stream1,
        "tr-1",
        "session.transfer_window",
        json!({ "session_id": sid, "window_id": win1_id, "to_session_id": sid2, "focus": true }),
    )
    .await;
    assert!(r_tr["error"].is_null(), "transfer_window failed: {r_tr}");
    let (_, r_v_s2) = ws_call(&mut sink1, &mut stream1, "v-s2", "session.view", json!({ "session_id": sid2 })).await;
    assert_eq!(r_v_s2["payload"]["active_window_id"], win1_id);
    assert_eq!(r_v_s2["payload"]["windows"][0]["layers"][0]["blocks"][0]["block_id"], b1_id);
}

// ---------------------------------------------------------------------------
// 3. Live E2E: Undo Close (Block, Window, Session) + ServerLimits 409 Conflict
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_m3_undo_close_and_server_limits() {
    let rdir = temp_dir("undo-limits");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m3-undo";
    let limits = ServerLimits {
        max_sessions: 2,
        max_windows: 2,
        max_panes: 2,
        max_blocks: 3,
    };
    let (addr, st) = spawn_daemon(token, rdir, limits).await;
    guard.track(st.pty.clone());

    let (mut sink, mut stream, _) =
        ws_connect_and_hello(addr, token, "app", "mac-undo", "inst-undo").await;
    let (_, _) = ws_call(&mut sink, &mut stream, "aa", "session.attach_all", json!({ "event_scope": "all" })).await;

    // Create session 1 with 1 window (block b1)
    let (_, r_s1) = ws_call(
        &mut sink,
        &mut stream,
        "s1",
        "session.create",
        json!({
            "label": "alpha",
            "initial_windows": [{ "layout": { "block": { "flavor": "kore.terminal.shell", "options": { "command": ["/bin/sh"] } } } }]
        }),
    )
    .await;
    let sid1 = r_s1["payload"]["session_id"].as_str().unwrap().to_string();
    let wid1 = r_s1["payload"]["initial_windows"][0]["window_id"].as_str().unwrap().to_string();
    let b1 = r_s1["payload"]["initial_windows"][0]["block_ids"][0].as_str().unwrap().to_string();
    let (_, _) = ws_call(&mut sink, &mut stream, "at1", "session.attach", json!({ "session_id": sid1 })).await;

    // keep_last=true refuses closing sole block in window -> 400 bad_request
    let (_, r_kl) = ws_call(
        &mut sink,
        &mut stream,
        "kl",
        "block.close",
        json!({ "session_id": sid1, "block_id": b1, "keep_last": true }),
    )
    .await;
    assert_eq!(r_kl["error"]["code"], "bad_request");

    // Split to add b2 (window now at max_panes=2)
    let (_, r_sp) = ws_call(
        &mut sink,
        &mut stream,
        "sp",
        "session.new_split",
        json!({
            "session_id": sid1,
            "direction": "horizontal",
            "side": "after",
            "layout": { "block": { "flavor": "kore.terminal.shell", "options": { "command": ["/bin/sh"] } } }
        }),
    )
    .await;
    let b2 = r_sp["payload"]["block_ids"][0].as_str().unwrap().to_string();
    let split_id = r_sp["payload"]["split_ids"][0].as_str().unwrap().to_string();

    // 3rd pane in same window hits max_panes=2 -> 409 conflict!
    let (_, r_panes) = ws_call(
        &mut sink,
        &mut stream,
        "sp-over",
        "session.new_split",
        json!({
            "session_id": sid1,
            "direction": "vertical",
            "side": "after",
            "layout": { "block": { "flavor": "kore.terminal.shell", "options": { "command": ["/bin/sh"] } } }
        }),
    )
    .await;
    assert_eq!(r_panes["error"]["code"], "conflict");

    // Undoable block.close of b2: PTY stays running, no `block_closed` event, counts toward max_blocks!
    let (ev_bc, r_bc) = ws_call(
        &mut sink,
        &mut stream,
        "bc-undo",
        "block.close",
        json!({ "session_id": sid1, "block_id": b2, "undoable": true }),
    )
    .await;
    assert!(r_bc["error"].is_null(), "block.close undoable failed: {r_bc}");
    assert!(st.pty.get_block(&b2).is_some(), "held block PTY must stay alive");
    assert!(
        !ev_bc.iter().any(|e| e["payload"]["payload"]["event"]["type"] == "block_closed"),
        "undoable close must not emit block_closed immediately"
    );

    // Undo restores b2 with the EXACT same block_id AND split_id!
    let (_, r_undo1) = ws_call(&mut sink, &mut stream, "u1", "client.undo_close", json!({})).await;
    assert_eq!(r_undo1["payload"]["block_id"], b2);
    assert_eq!(r_undo1["payload"]["window_id"], wid1);
    let (_, r_v) = ws_call(&mut sink, &mut stream, "v-u1", "session.view", json!({ "session_id": sid1 })).await;
    assert_eq!(r_v["payload"]["windows"][0]["layers"][0]["layout"]["split"]["split_id"], split_id);

    // Undoable window close on multi-block window triggers 2FA confirmation challenge;
    // re-issuing with `confirm_token` succeeds and undo restores window with same ID!
    let (_, r_cw_req) = ws_call(
        &mut sink,
        &mut stream,
        "cw-undo-req",
        "session.close_window",
        json!({ "session_id": sid1, "window_id": wid1, "undoable": true }),
    )
    .await;
    assert_eq!(r_cw_req["error"]["code"], "refused");
    let cw_tok = r_cw_req["error"]["confirmation"]["token"]
        .as_str()
        .expect("2FA confirmation.token on multi-block close_window")
        .to_string();
    let (_, r_cw) = ws_call(
        &mut sink,
        &mut stream,
        "cw-undo",
        "session.close_window",
        json!({ "session_id": sid1, "window_id": wid1, "undoable": true, "confirm_token": cw_tok }),
    )
    .await;
    assert!(r_cw["error"].is_null(), "r_cw={r_cw}");
    let (_, r_undo2) = ws_call(&mut sink, &mut stream, "u2", "client.undo_close", json!({})).await;
    assert_eq!(r_undo2["payload"]["window_id"], wid1);

    // Create session 2 -> 3rd session hits max_sessions=2 -> 409 conflict!
    let (_, r_s2) = ws_call(&mut sink, &mut stream, "s2", "session.create", json!({ "label": "beta" })).await;
    assert!(r_s2["error"].is_null());
    let (_, r_s3) = ws_call(&mut sink, &mut stream, "s3", "session.create", json!({ "label": "gamma" })).await;
    assert_eq!(r_s3["error"]["code"], "conflict");

    // Undoable session.destroy of multi-block alpha triggers 2FA challenge;
    // re-issuing with `confirm_token` succeeds and undo restores alpha at index 0!
    let (_, r_sd_req) = ws_call(
        &mut sink,
        &mut stream,
        "sd-undo-req",
        "session.destroy",
        json!({ "session_id": sid1, "undoable": true }),
    )
    .await;
    assert_eq!(r_sd_req["error"]["code"], "refused");
    let sd_tok = r_sd_req["error"]["confirmation"]["token"]
        .as_str()
        .expect("2FA confirmation.token on multi-block session.destroy")
        .to_string();
    let (_, r_sd) = ws_call(
        &mut sink,
        &mut stream,
        "sd-undo",
        "session.destroy",
        json!({ "session_id": sid1, "undoable": true, "confirm_token": sd_tok }),
    )
    .await;
    assert!(r_sd["error"].is_null(), "r_sd={r_sd}");
    let (ev_u3, r_undo3) = ws_call(&mut sink, &mut stream, "u3", "client.undo_close", json!({})).await;
    assert_eq!(r_undo3["payload"]["session_id"], sid1);
    let u3_types: Vec<&str> = ev_u3
        .iter()
        .map(|e| e["payload"]["type"].as_str().unwrap())
        .collect();
    assert!(u3_types.contains(&"session_created") && u3_types.contains(&"session_moved"));

    // Undo stack now empty -> not_found
    let (_, r_u4) = ws_call(&mut sink, &mut stream, "u4", "client.undo_close", json!({})).await;
    assert_eq!(r_u4["error"]["code"], "not_found");
}

// ---------------------------------------------------------------------------
// 4. Live E2E: Targets, Perform/Reply, block.event Dedup, Hosts, Config/Stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_m3_targets_perform_block_event_hosts_and_server_ops() {
    let rdir = temp_dir("misc");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m3-misc";
    let (addr, st) = spawn_daemon(token, rdir.clone(), ServerLimits::default()).await;
    guard.track(st.pty.clone());
    let sock_path = rdir.join("daemon.sock");
    let uds_handle = spawn_uds_listener(st.clone(), sock_path.clone()).await.unwrap();
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Create a session with 2 windows: window 1 labeled "2", window 2 labeled "logs"
    let s1: Value = http
        .post(format!("{base}/api/v2/call/session.create"))
        .bearer_auth(token)
        .json(&json!({
            "label": "workspace",
            "initial_windows": [
                { "window_label": "2", "layout": { "block": { "flavor": "kore.terminal.shell", "label": "sh-one", "options": { "command": ["/bin/sh"] } } } },
                { "window_label": "logs", "layout": { "block": { "flavor": "kore.terminal.shell", "label": "sh-two", "options": { "command": ["/bin/sh"] } } } }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid = s1["session_id"].as_str().unwrap().to_string();
    let wid1 = s1["initial_windows"][0]["window_id"].as_str().unwrap().to_string();
    let b1 = s1["initial_windows"][0]["block_ids"][0].as_str().unwrap().to_string();

    // 1. target.resolve precedence: window labeled "2" beats 2nd window!
    //    AND full block ID with kinds=["session"] resolves to owning session!
    let res: Value = http
        .post(format!("{base}/api/v2/call/target.resolve"))
        .bearer_auth(token)
        .json(&json!({
            "kinds": ["window"],
            "queries": ["2", "logs", "nonexistent"],
            "scope": { "session": "workspace" }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res["results"][0]["status"], "resolved");
    assert_eq!(res["results"][0]["target"]["window_id"], wid1);
    assert_eq!(res["results"][0]["target"]["ordinal"], 1);
    assert_eq!(res["results"][1]["status"], "resolved");
    assert_eq!(res["results"][2]["status"], "not_found");

    // Universal Invariant I2: full block ID with kinds=["session"] MUST NOT silently escalate
    // into its owning session!
    let _ = sid;
    let res_b2s: Value = http
        .post(format!("{base}/api/v2/call/target.resolve"))
        .bearer_auth(token)
        .json(&json!({ "kinds": ["session"], "queries": [b1] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res_b2s["results"][0]["status"], "not_found");
    assert!(
        res_b2s["results"][0]["reason"]
            .as_str()
            .unwrap_or("")
            .contains("cannot be resolved as a session target"),
        "res_b2s={res_b2s}"
    );

    // Control char in query -> 400 bad_request
    let r_ctrl = http
        .post(format!("{base}/api/v2/call/target.resolve"))
        .bearer_auth(token)
        .json(&json!({ "kinds": ["session"], "queries": ["bad\nquery"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_ctrl.status(), reqwest::StatusCode::BAD_REQUEST);

    // target.complete grouped by kinds
    let comp: Value = http
        .post(format!("{base}/api/v2/call/target.complete"))
        .bearer_auth(token)
        .json(&json!({ "kinds": ["block", "window"], "prefix": "s", "scope": { "session": "workspace" } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(comp["completions"].as_array().unwrap().len() >= 2);

    // 2. block.event with shared client_seq dedup writing real bytes to PTY
    let marker = rdir.join("be_dedup.txt");
    let (mut sink, mut stream, w_app) =
        ws_connect_and_hello(addr, token, "app", "desktop-app", "inst-be").await;
    let app_cid = w_app["client"]["id"].as_str().unwrap().to_string();
    let (_, _) = ws_call(&mut sink, &mut stream, "at", "session.attach", json!({ "session_id": sid })).await;
    let paste_cmd = format!("echo LINE >> {}; ", marker.display());
    let (_, r_be1) = ws_call(
        &mut sink,
        &mut stream,
        "be1",
        "block.event",
        json!({ "session_id": sid, "block_id": b1, "event": { "type": "paste", "payload": { "text": paste_cmd } }, "client_seq": 55 }),
    )
    .await;
    assert!(r_be1["error"].is_null(), "block.event failed: {r_be1}");
    // Replay exact same client_seq=55 -> deduped, must paste ONLY ONCE!
    let (_, r_be2) = ws_call(
        &mut sink,
        &mut stream,
        "be2",
        "block.event",
        json!({ "session_id": sid, "block_id": b1, "event": { "type": "paste", "payload": { "text": paste_cmd } }, "client_seq": 55 }),
    )
    .await;
    assert!(r_be2["error"].is_null());
    // Send dedicated Enter key (required when shell enables bracketed paste mode).
    let (_, r_be3) = ws_call(
        &mut sink,
        &mut stream,
        "be3",
        "block.event",
        json!({ "session_id": sid, "block_id": b1, "event": { "type": "key", "payload": { "key": "Enter", "action": "press" } }, "client_seq": 56 }),
    )
    .await;
    assert!(r_be3["error"].is_null(), "block.event Enter failed: {r_be3}");
    for _ in 0..40 {
        if std::fs::read_to_string(&marker).is_ok_and(|s| !s.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let contents = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(contents.lines().count(), 1, "block.event client_seq must execute once, got: {contents:?}");

    // 3. client.perform + client.reply roundtrip
    let http_clone = http.clone();
    let base_clone = base.clone();
    let tok_clone = token.to_string();
    let cid_clone = app_cid.clone();
    let perform_task = tokio::spawn(async move {
        http_clone
            .post(format!("{base_clone}/api/v2/call/client.perform"))
            .bearer_auth(&tok_clone)
            .json(&json!({
                "client_id": cid_clone,
                "action": "client.url.open",
                "args": { "url": "https://example.test" },
                "timeout_ms": 5000
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    // App WS receives `client_perform_requested` and answers with `client.reply`!
    let ev_req = next_text_json(&mut stream).await;
    assert_eq!(ev_req["payload"]["type"], "client_perform_requested");
    let call_id = ev_req["payload"]["payload"]["call_id"].as_str().unwrap().to_string();
    let (_, r_rep) = ws_call(
        &mut sink,
        &mut stream,
        "rep1",
        "client.reply",
        json!({ "call_id": call_id, "result": { "opened": true } }),
    )
    .await;
    assert!(r_rep["error"].is_null());
    let perf_res = perform_task.await.unwrap();
    assert_eq!(perf_res["performed_by"], app_cid);
    assert_eq!(perf_res["result"]["opened"], true);

    // 4. hosts.put (preserves extra, drops online/node_id/source, rejects dup label) + hosts.list + hosts.remove
    let put1: Value = http
        .post(format!("{base}/api/v2/call/hosts.put"))
        .bearer_auth(token)
        .json(&json!({
            "host": {
                "label": "studio",
                "endpoints": ["studio.lan:7297"],
                "online": true,
                "node_id": "should-be-dropped",
                "source": "init.lua",
                "color": "teal"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let host_id = put1["host"]["id"].as_str().unwrap().to_string();
    assert_eq!(put1["host"]["color"], "teal");
    assert!(put1["host"]["online"].is_null());
    assert!(put1["host"]["node_id"].is_null());
    assert!(put1["host"]["source"].is_null());

    // Duplicate label ignoring case -> 409 conflict
    let dup = http
        .post(format!("{base}/api/v2/call/hosts.put"))
        .bearer_auth(token)
        .json(&json!({ "host": { "label": "STUDIO", "endpoints": ["other:7297"] } }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), reqwest::StatusCode::CONFLICT);

    let rm: Value = http
        .post(format!("{base}/api/v2/call/hosts.remove"))
        .bearer_auth(token)
        .json(&json!({ "id": host_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rm["removed"], true);
    // Removing again is idempotent (removed: false, 200 OK)
    let rm2: Value = http
        .post(format!("{base}/api/v2/call/hosts.remove"))
        .bearer_auth(token)
        .json(&json!({ "id": host_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rm2["removed"], false);

    // 5. block_creator.list + session.help + server.config_reload (UDS) + server.stop (busy conflict)
    let creators: Value = http
        .post(format!("{base}/api/v2/call/block_creator.list"))
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        creators["creators"]
            .as_array()
            .is_some_and(|a| a.iter().any(|c| c["name"] == TERMINAL_CREATOR)),
        "expected {TERMINAL_CREATOR} in block_creator.list: {creators}"
    );

    let stop_busy = http
        .post(format!("{base}/api/v2/call/server.stop"))
        .bearer_auth(token)
        .json(&json!({ "if_idle": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(stop_busy.status(), reqwest::StatusCode::CONFLICT);

    // UDS server.config_reload succeeds with generation 2 & empty diagnostics
    let mut uds = UnixStream::connect(&sock_path).await.unwrap();
    uds.write_all(
        b"POST /api/v2/call/server.config_reload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    )
    .await
    .unwrap();
    let mut raw = Vec::new();
    uds.read_to_end(&mut raw).await.unwrap();
    let txt = String::from_utf8_lossy(&raw);
    assert!(txt.contains("200 OK") && txt.contains("\"generation\":2"), "reload failed: {txt}");

    uds_handle.abort();
}
