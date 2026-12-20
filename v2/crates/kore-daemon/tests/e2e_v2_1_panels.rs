//! Kore v2.1 Polymorphic Panels (`terminal` | `file` | `browser` | `kore.panel.*`) E2E tests:
//! - Mixed-flavor Tab: `file` panel + split right `browser` panel + split down `terminal` panel in ONE Tab.
//! - Zero PTYs spawned for `file`, `browser`, and custom virtual panels.
//! - `session.set_block_config` (replace, shallow merge, clear) updates `session.view`, persists to
//!   `object_model.json`, and emits ordered `block_config_changed` + `session_view_changed` events.
//! - Float/dock, zoom, undo-close, and snapshot reload (`reconcile_boot`) preserve `flavor` and `panel_config`.
//! - Terminal-only RPCs (`write`, `capture`, `data.connect`, `block.event` key) are cleanly guarded for
//!   non-terminal flavors, while `resize` and `block.event(focus)` are safe no-ops.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use kore_daemon::model_store::{load_existing_store, object_model_path, ModelStore};
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::object_model::{
    BlockId, LocalPty, ServerLimits, BROWSER_CREATOR, BROWSER_FLAVOR, FILE_CREATOR, FILE_FLAVOR,
    PANEL_CREATOR, TERMINAL_CREATOR, TERMINAL_SHELL_FLAVOR,
};
use kore_pty::PtyManager;
use serde_json::{json, Value};
use tokio::net::TcpListener;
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
        "kpnl-{short_tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..6]
    ));
    kore_proto::fs_sec::ensure_private_dir(&p).unwrap();
    p
}

async fn spawn_daemon(token: &str, runtime_dir: PathBuf) -> (SocketAddr, DaemonState) {
    let pty = PtyManager::boot("h-pnl".into(), runtime_dir.clone())
        .await
        .unwrap();
    let state = DaemonState::new(
        "h-pnl".into(),
        "pnl-box".into(),
        "pnl-host".into(),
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
    let state = state.with_v2_1(ident, ms).with_limits(ServerLimits::default());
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
                "kind": "app",
                "platform": "macos",
                "name": "panel-test",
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

async fn ws_call(
    sink: &mut WsSink,
    stream: &mut WsStream,
    id: &str,
    method: &str,
    payload: Value,
) -> (Vec<Value>, Value) {
    sink.send(WsMsg::Text(
        json!({
            "t": "request",
            "id": id,
            "method": method,
            "payload": payload,
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let mut events = Vec::new();
    loop {
        let msg = next_text_json(stream).await;
        if msg["t"] == "response" && msg["id"] == id {
            return (events, msg);
        }
        events.push(msg);
    }
}

fn find_block_in_view<'a>(view: &'a Value, block_id: &str) -> Option<&'a Value> {
    for w in view["windows"].as_array()? {
        for l in w["layers"].as_array()? {
            for b in l["blocks"].as_array()? {
                if b["block_id"].as_str() == Some(block_id) {
                    return Some(b);
                }
            }
        }
    }
    None
}

#[tokio::test]
async fn e2e_polymorphic_panels_lifecycle_config_events_guards_and_reload() {
    let rdir = temp_dir("poly");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-panels-e2e";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());

    let (mut sink1, mut stream1, _) = ws_connect_and_hello(addr, token, "mac-1", "inst-p1").await;
    let (mut sink2, mut stream2, _) = ws_connect_and_hello(addr, token, "web-2", "inst-p2").await;

    let (_, r) = ws_call(
        &mut sink1,
        &mut stream1,
        "att-all",
        "session.attach_all",
        json!({ "event_scope": "all" }),
    )
    .await;
    assert!(r["error"].is_null(), "attach_all failed: {r}");

    // 0. Verify block_creator.list & help.all advertise kore.file, kore.browser, session.set_block_config
    let (_, r_creators) = ws_call(&mut sink1, &mut stream1, "bc-1", "block_creator.list", json!({})).await;
    assert!(r_creators["error"].is_null());
    let creator_names: Vec<&str> = r_creators["payload"]["creators"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    assert!(creator_names.contains(&FILE_CREATOR), "missing kore.file: {creator_names:?}");
    assert!(creator_names.contains(&BROWSER_CREATOR), "missing kore.browser: {creator_names:?}");

    let (_, r_help) = ws_call(&mut sink1, &mut stream1, "help-1", "help.all", json!({})).await;
    assert!(r_help["payload"]["methods"]["session.set_block_config"].is_object());

    // 1. Create a Session with ONE Tab starting as a `file` panel -> ZERO PTYs spawned!
    let (_, r_sc) = ws_call(
        &mut sink1,
        &mut stream1,
        "sc-1",
        "session.create",
        json!({
            "label": "poly-project",
            "initial_windows": [{
                "window_label": "Workspace",
                "layout": {
                    "block": {
                        "flavor": "file",
                        "label": "Repo Files",
                        "panel_config": { "path": "/workspace/kore" }
                    }
                }
            }]
        }),
    )
    .await;
    assert!(r_sc["error"].is_null(), "session.create failed: {r_sc}");
    let sid = r_sc["payload"]["session_id"].as_str().unwrap().to_string();
    let file_bid = r_sc["payload"]["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(st.pty.list_blocks().len(), 0, "file panel MUST NOT spawn any PTY");

    // Attach both clients so client 2 also receives ordered session events.
    let (_, r_a1) = ws_call(&mut sink1, &mut stream1, "a1", "session.attach", json!({ "session_id": sid })).await;
    assert!(r_a1["error"].is_null());
    let (_, r_a2) = ws_call(&mut sink2, &mut stream2, "a2", "session.attach", json!({ "session_id": sid })).await;
    assert!(r_a2["error"].is_null());

    // 2. Split right with a `browser` panel using top-level shorthand -> STILL ZERO PTYs!
    let (_, r_split_browser) = ws_call(
        &mut sink1,
        &mut stream1,
        "sp-browser",
        "session.new_split",
        json!({
            "session_id": sid,
            "anchor_id": file_bid,
            "direction": "horizontal",
            "side": "after",
            "flavor": "browser",
            "label": "Preview",
            "panel_config": { "url": "http://localhost:3000" }
        }),
    )
    .await;
    assert!(r_split_browser["error"].is_null(), "browser split failed: {r_split_browser}");
    let browser_bid = r_split_browser["payload"]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(st.pty.list_blocks().len(), 0, "browser panel MUST NOT spawn any PTY");

    // 3. Split down from browser with a `terminal` panel -> EXACTLY ONE PTY spawned!
    let (_, r_split_term) = ws_call(
        &mut sink1,
        &mut stream1,
        "sp-term",
        "session.new_split",
        json!({
            "session_id": sid,
            "anchor_id": browser_bid,
            "direction": "vertical",
            "side": "after",
            "layout": {
                "block": {
                    "flavor": "terminal",
                    "label": "Shell",
                    "options": { "command": ["/bin/sh"] }
                }
            }
        }),
    )
    .await;
    assert!(r_split_term["error"].is_null(), "terminal split failed: {r_split_term}");
    let term_bid = r_split_term["payload"]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(st.pty.list_blocks().len(), 1, "only the terminal panel may spawn a PTY");
    assert_eq!(st.pty.list_blocks()[0].id, term_bid);

    // 4. Verify all 3 polymorphic panels exist in ONE Tab in `session.view`!
    let (_, r_view) = ws_call(&mut sink1, &mut stream1, "v1", "session.view", json!({ "session_id": sid })).await;
    assert!(r_view["error"].is_null());
    let view = &r_view["payload"];
    assert_eq!(view["windows"].as_array().unwrap().len(), 1, "all 3 panels in ONE Tab");
    let b_file = find_block_in_view(view, &file_bid).expect("file block in view");
    assert_eq!(b_file["creator_name"], FILE_CREATOR);
    assert_eq!(b_file["flavor"], FILE_FLAVOR);
    assert_eq!(b_file["panel_config"]["path"], "/workspace/kore");

    let b_browser = find_block_in_view(view, &browser_bid).expect("browser block in view");
    assert_eq!(b_browser["creator_name"], BROWSER_CREATOR);
    assert_eq!(b_browser["flavor"], BROWSER_FLAVOR);
    assert_eq!(b_browser["panel_config"]["url"], "http://localhost:3000");

    let b_term = find_block_in_view(view, &term_bid).expect("terminal block in view");
    assert_eq!(b_term["creator_name"], TERMINAL_CREATOR);
    assert_eq!(b_term["flavor"], TERMINAL_SHELL_FLAVOR);
    assert!(b_term.get("panel_config").is_none(), "unset panel_config must be omitted for Rex compat");

    // 5. Update `panel_config` via `session.set_block_config` (replace & merge) and verify ordered events!
    // Drain any prior events on client 2 first by doing a sync RPC on client 2.
    let (_, _) = ws_call(&mut sink2, &mut stream2, "sync-c2", "session.view", json!({ "session_id": sid })).await;

    let (ev_cfg, r_cfg) = ws_call(
        &mut sink1,
        &mut stream1,
        "cfg-file",
        "session.set_block_config",
        json!({
            "session_id": sid,
            "block_id": file_bid,
            "panel_config": { "path": "/workspace/kore/v2" }
        }),
    )
    .await;
    assert!(r_cfg["error"].is_null(), "set_block_config failed: {r_cfg}");
    let rev_after_file_cfg = r_cfg["payload"]["revision"].as_u64().unwrap();
    let cfg_types: Vec<&str> = ev_cfg
        .iter()
        .filter_map(|e| e["payload"]["payload"]["event"]["type"].as_str())
        .collect();
    assert_eq!(
        cfg_types,
        vec!["block_config_changed", "session_view_changed"],
        "ordered events must be block_config_changed -> session_view_changed, got: {ev_cfg:?}"
    );
    assert_eq!(
        ev_cfg[0]["payload"]["payload"]["event"]["payload"]["panel_config"]["path"],
        "/workspace/kore/v2"
    );
    assert_eq!(
        ev_cfg[1]["payload"]["payload"]["event"]["payload"]["revision"],
        rev_after_file_cfg
    );

    // Client 2 must also receive the exact same ordered events!
    let c2_ev1 = next_text_json(&mut stream2).await;
    let c2_ev2 = next_text_json(&mut stream2).await;
    assert_eq!(c2_ev1["payload"]["payload"]["event"]["type"], "block_config_changed");
    assert_eq!(c2_ev1["payload"]["payload"]["event"]["payload"]["block_id"], file_bid);
    assert_eq!(
        c2_ev1["payload"]["payload"]["event"]["payload"]["panel_config"]["path"],
        "/workspace/kore/v2"
    );
    assert_eq!(c2_ev2["payload"]["payload"]["event"]["type"], "session_view_changed");
    assert_eq!(c2_ev2["payload"]["payload"]["event"]["payload"]["revision"], rev_after_file_cfg);

    // Shallow-merge browser config (`merge: true`)
    let (_, r_merge) = ws_call(
        &mut sink1,
        &mut stream1,
        "cfg-browser-merge",
        "session.set_block_config",
        json!({
            "session_id": sid,
            "block_id": browser_bid,
            "panel_config": { "zoom": 1.25 },
            "merge": true
        }),
    )
    .await;
    assert!(r_merge["error"].is_null(), "merge config failed: {r_merge}");
    let (_, r_view2) = ws_call(&mut sink1, &mut stream1, "v2", "session.view", json!({ "session_id": sid })).await;
    let b_browser2 = find_block_in_view(&r_view2["payload"], &browser_bid).unwrap();
    assert_eq!(b_browser2["panel_config"]["url"], "http://localhost:3000");
    assert_eq!(b_browser2["panel_config"]["zoom"], 1.25);

    // 6. Guard terminal-only RPCs on non-terminal blocks (NO PANICS!)
    let (_, r_write) = ws_call(
        &mut sink1,
        &mut stream1,
        "guard-write",
        "kore.terminal.write",
        json!({ "session_id": sid, "block_id": file_bid, "args": { "data": "ls\n" } }),
    )
    .await;
    assert_eq!(r_write["error"]["code"], "bad_request", "write on file block must fail cleanly: {r_write}");

    let (_, r_cap) = ws_call(
        &mut sink1,
        &mut stream1,
        "guard-cap",
        "block.method",
        json!({ "session_id": sid, "block_id": browser_bid, "method": "capture" }),
    )
    .await;
    assert_eq!(r_cap["error"]["code"], "bad_request", "capture on browser block must fail cleanly: {r_cap}");

    let (_, r_resize) = ws_call(
        &mut sink1,
        &mut stream1,
        "guard-resize",
        "block.method",
        json!({ "session_id": sid, "block_id": browser_bid, "method": "resize", "args": { "columns": 100, "rows": 30 } }),
    )
    .await;
    assert!(r_resize["error"].is_null(), "resize on non-terminal block must be a safe no-op: {r_resize}");

    let (_, r_ev_key) = ws_call(
        &mut sink1,
        &mut stream1,
        "guard-ev-key",
        "block.event",
        json!({ "session_id": sid, "block_id": file_bid, "event": { "type": "key", "payload": { "key": "a" } } }),
    )
    .await;
    assert_eq!(r_ev_key["error"]["code"], "bad_request", "key block.event on file block must fail cleanly");

    let (_, r_ev_focus) = ws_call(
        &mut sink1,
        &mut stream1,
        "guard-ev-focus",
        "block.event",
        json!({ "session_id": sid, "block_id": file_bid, "event": { "type": "focus", "payload": { "focused": true } } }),
    )
    .await;
    assert!(r_ev_focus["error"].is_null(), "focus block.event on non-terminal block must be a safe no-op");

    let (_, r_dc) = ws_call(
        &mut sink1,
        &mut stream1,
        "guard-dc",
        "data.connect",
        json!({ "session_id": sid, "block_id": browser_bid, "data_ref_id": "terminal" }),
    )
    .await;
    assert_eq!(r_dc["error"]["code"], "bad_request", "data.connect on browser block must fail cleanly: {r_dc}");

    // 7. Float/dock, zoom, undo-close, and custom extensible flavor preserve flavor & panel_config!
    let (_, r_float) = ws_call(
        &mut sink1,
        &mut stream1,
        "flt-1",
        "session.float_block",
        json!({ "session_id": sid, "block_id": browser_bid, "bounds": [0.1, 0.1, 0.6, 0.6] }),
    )
    .await;
    assert!(r_float["error"].is_null(), "float browser failed: {r_float}");

    let (_, r_zoom) = ws_call(
        &mut sink1,
        &mut stream1,
        "zm-1",
        "session.zoom_block",
        json!({ "session_id": sid, "block_id": file_bid, "zoom": true }),
    )
    .await;
    assert!(r_zoom["error"].is_null(), "zoom file failed: {r_zoom}");
    let (_, r_unzoom) = ws_call(
        &mut sink1,
        &mut stream1,
        "zm-2",
        "session.zoom_block",
        json!({ "session_id": sid, "block_id": file_bid, "zoom": false }),
    )
    .await;
    assert!(r_unzoom["error"].is_null());

    // Dock browser back into tiled split beside file block
    let (_, r_dock) = ws_call(
        &mut sink1,
        &mut stream1,
        "dock-1",
        "session.move_block",
        json!({
            "session_id": sid,
            "block_id": browser_bid,
            "anchor_block_id": file_bid,
            "direction": "horizontal",
            "side": "after"
        }),
    )
    .await;
    assert!(r_dock["error"].is_null(), "dock browser failed: {r_dock}");

    // Undo-close on `file` panel -> removed then restored with exact flavor & panel_config!
    let (_, r_close) = ws_call(
        &mut sink1,
        &mut stream1,
        "cls-file",
        "block.close",
        json!({ "session_id": sid, "block_id": file_bid, "undoable": true }),
    )
    .await;
    assert!(r_close["error"].is_null(), "undoable close failed: {r_close}");

    let (_, r_undo) = ws_call(&mut sink1, &mut stream1, "undo-1", "client.undo_close", json!({})).await;
    assert!(r_undo["error"].is_null(), "undo_close failed: {r_undo}");
    assert_eq!(r_undo["payload"]["block_id"], file_bid);

    let (_, r_view_undo) = ws_call(&mut sink1, &mut stream1, "v-undo", "session.view", json!({ "session_id": sid })).await;
    let b_file_restored = find_block_in_view(&r_view_undo["payload"], &file_bid)
        .expect("file block must be restored after undo_close");
    assert_eq!(b_file_restored["flavor"], FILE_FLAVOR);
    assert_eq!(b_file_restored["panel_config"]["path"], "/workspace/kore/v2");

    // Detached custom extensible panel (`kore.panel.diff`) via `session.new_block` -> still 1 PTY total!
    let (_, r_custom) = ws_call(
        &mut sink1,
        &mut stream1,
        "nb-custom",
        "session.new_block",
        json!({
            "session_id": sid,
            "flavor": "kore.panel.diff",
            "label": "PR Diff",
            "panel_config": { "base": "develop", "head": "HEAD" }
        }),
    )
    .await;
    assert!(r_custom["error"].is_null(), "custom panel new_block failed: {r_custom}");
    let custom_bid = r_custom["payload"]["block_id"].as_str().unwrap().to_string();
    assert_eq!(st.pty.list_blocks().len(), 1, "custom virtual panel MUST NOT spawn any PTY");

    // 8. Snapshot persistence + simulated daemon restart (`reconcile_boot` with ZERO local PTYs):
    //    `file`, `browser`, and `kore.panel.diff` MUST all survive with flavor & panel_config intact!
    st.model_store.flush_sync().unwrap();
    let reloaded = load_existing_store(&object_model_path(&rdir))
        .unwrap()
        .expect("object_model.json must exist on disk");
    let empty_ptys: BTreeMap<BlockId, LocalPty> = BTreeMap::new();
    let unapplied = reloaded.reconcile_boot(&empty_ptys);
    let post_boot = unapplied.store();
    post_boot.check_invariants().unwrap();

    let fb = post_boot
        .block(&BlockId::new(&file_bid))
        .expect("file panel must survive daemon restart without a PTY");
    assert_eq!(fb.creator_name, FILE_CREATOR);
    assert_eq!(fb.flavor, FILE_FLAVOR);
    assert_eq!(fb.panel_config.as_ref().unwrap()["path"], "/workspace/kore/v2");

    let bb = post_boot
        .block(&BlockId::new(&browser_bid))
        .expect("browser panel must survive daemon restart without a PTY");
    assert_eq!(bb.creator_name, BROWSER_CREATOR);
    assert_eq!(bb.flavor, BROWSER_FLAVOR);
    assert_eq!(bb.panel_config.as_ref().unwrap()["url"], "http://localhost:3000");
    assert_eq!(bb.panel_config.as_ref().unwrap()["zoom"], 1.25);

    let cb = post_boot
        .block(&BlockId::new(&custom_bid))
        .expect("custom panel must survive daemon restart without a PTY");
    assert_eq!(cb.creator_name, PANEL_CREATOR);
    assert_eq!(cb.flavor, "kore.panel.diff");
    assert_eq!(cb.panel_config.as_ref().unwrap()["base"], "develop");

    // Terminal block with no PTY on boot is properly removed as expected.
    assert!(
        post_boot.block(&BlockId::new(&term_bid)).is_none(),
        "dead terminal block with no PTY/checkpoint should still be reconciled out"
    );
}
