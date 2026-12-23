//! Real End-to-End Tests for Track ②:
//! - Full Agent Auto-Injection (Env, Hook, Prompt, Skill, Activity)
//! - M4 `kore.terminal.*` / `com.superlogical.terminal.*` / `block.method` RPCs
//! - Real v2.1 `block_event` emission on `EventBus` (OSC 7501, OSC 7577, title, pwd, bell,
//!   progress_report, desktop_notification, size_changed, child_exited)
//! - `claude` / `codex` / `agy` skill + hook install / status / uninstall idempotency.

mod common;

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use kore_daemon::agent_inject::{
    build_hook_event_osc, format_osc7501, format_osc7577_signed, format_osc777,
    inspect_agent_integrations, install_agent_integrations, uninstall_agent_integrations,
};
use kore_daemon::model_store::{object_model_path, ModelStore};
use kore_daemon::server::{build_router, DaemonState};
use kore_proto::object_model::{
    BlockEventPayload, ServerLimits, TerminalEvent, TERMINAL_CREATOR,
};
use kore_proto::APP_VERSION;
use kore_pty::PtyManager;
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn temp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "kore-v21-inject-{tag}-{}-{}",
        std::process::id(),
        &Uuid::new_v4().simple().to_string()[..8]
    ));
    kore_proto::fs_sec::ensure_private_dir(&p).unwrap();
    p
}

async fn spawn_daemon(token: &str, runtime_dir: PathBuf) -> (SocketAddr, DaemonState) {
    let pty = PtyManager::boot("h-inject".into(), runtime_dir.clone())
        .await
        .unwrap();
    let state = DaemonState::new(
        "h-inject".into(),
        "inject-box".into(),
        "inject-host".into(),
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
    let sock_url = format!("unix://{}/daemon.sock", runtime_dir.display());
    state.pty.set_server_env(sock_url, ident.node_id.0.clone());
    let state = state
        .with_v2_1(ident, ms)
        .with_limits(ServerLimits::default());
    let _bridge = state.spawn_global_event_bridge();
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

async fn next_text_json(stream: &mut WsStream, timeout_secs: u64) -> Option<Value> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(s)))) => return Some(serde_json::from_str(&s).unwrap()),
            Ok(Some(Ok(_))) => continue,
            Ok(None) | Ok(Some(Err(_))) => return None,
            Err(_) => continue,
        }
    }
    None
}

async fn ws_connect_and_hello(
    addr: SocketAddr,
    token: &str,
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
                "kind": "cli",
                "platform": "linux",
                "name": "e2e-inject",
                "instance_id": instance_id,
            }
        })
        .to_string(),
    ))
    .await
    .unwrap();
    let welcome = next_text_json(&mut stream, 5)
        .await
        .expect("expected welcome frame");
    assert_eq!(welcome["t"], "welcome", "unexpected frame: {welcome}");
    (sink, stream, welcome)
}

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
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        let frame = next_text_json(stream, 2)
            .await
            .unwrap_or_else(|| panic!("timed out waiting for response id={id} method={method}"));
        if frame["t"] == "response" && frame["id"] == id {
            return (events, frame);
        }
        events.push(frame);
    }
    panic!("timed out waiting for response id={id}");
}

/// Wait until a `block_event` matching `event_name` arrives on the WS event stream.
async fn wait_for_block_event(
    stream: &mut WsStream,
    pre_collected: &[Value],
    block_id: &str,
    event_name: &str,
    timeout_secs: u64,
) -> BlockEventPayload {
    let extract = |frame: &Value| -> Option<BlockEventPayload> {
        if frame["t"] != "event" {
            return None;
        }
        let pl = &frame["payload"];
        if pl["type"] != "session_event" {
            return None;
        }
        let inner = &pl["payload"]["event"];
        if inner["type"] != "block_event" {
            return None;
        }
        let be: BlockEventPayload = serde_json::from_value(inner["payload"].clone()).ok()?;
        if be.block_id.0 == block_id && be.name == event_name {
            Some(be)
        } else {
            None
        }
    };

    for f in pre_collected {
        if let Some(be) = extract(f) {
            return be;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        if let Some(frame) = next_text_json(stream, 1).await {
            if let Some(be) = extract(&frame) {
                return be;
            }
        }
    }
    panic!("timed out waiting for block_event name={event_name} on {block_id}");
}

#[tokio::test]
async fn e2e_pty_env_injection_full_kore_vars_and_zero_token_leak() {
    let rdir = temp_dir("env");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let daemon_secret = "super-secret-daemon-bearer-token-never-leak";
    let (addr, st) = spawn_daemon(daemon_secret, rdir.clone()).await;
    guard.track(st.pty.clone());

    let (mut sink, mut stream, _) = ws_connect_and_hello(addr, daemon_secret, "inst-env-1").await;

    let env_dump_file = rdir.join("child_env.txt");
    let dump_cmd = format!("env > {}; sleep 15", env_dump_file.display());
    let (_, r_create) = ws_call(
        &mut sink,
        &mut stream,
        "c1",
        "session.create",
        json!({
            "label": "env-test",
            "initial_windows": [{
                "window_label": "w1",
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "label": "shell-env",
                        "options": {
                            "command": ["/bin/sh", "-c", dump_cmd],
                            "agent": "claude",
                            "env": {
                                "USER_CUSTOM": "ok123",
                                "KORE_TOKEN": "attempted-spoof",
                                "KORE_BLOCK": "block:spoofed00",
                                "KORE_WINDOW": "window:spoofed00"
                            }
                        }
                    }
                }
            }]
        }),
    )
    .await;
    assert!(r_create["error"].is_null(), "session.create failed: {r_create}");
    let sid = r_create["payload"]["session_id"].as_str().unwrap().to_string();
    let wid = r_create["payload"]["initial_windows"][0]["window_id"]
        .as_str()
        .unwrap()
        .to_string();
    let bid = r_create["payload"]["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();

    // Wait for child shell to dump its environment.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut raw_env = String::new();
    while Instant::now() < deadline {
        if let Ok(s) = fs::read_to_string(&env_dump_file) {
            if s.contains("KORE_BLOCK=") {
                raw_env = s;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!raw_env.is_empty(), "child shell never dumped its env");

    let map: HashMap<String, String> = raw_env
        .lines()
        .filter_map(|line| line.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();

    assert_eq!(map.get("KORE_SESSION").map(String::as_str), Some(sid.as_str()));
    assert_eq!(map.get("KORE_WINDOW").map(String::as_str), Some(wid.as_str()));
    assert_eq!(map.get("KORE_BLOCK").map(String::as_str), Some(bid.as_str()));
    assert_eq!(
        map.get("KORE_HOST").map(String::as_str),
        Some(st.identity.node_id.0.as_str())
    );
    assert_eq!(
        map.get("KORE_SERVER").map(String::as_str),
        Some(format!("unix://{}/daemon.sock", rdir.display()).as_str())
    );
    assert_eq!(map.get("TERM_PROGRAM").map(String::as_str), Some("kore"));
    assert_eq!(
        map.get("TERM_PROGRAM_VERSION").map(String::as_str),
        Some(APP_VERSION)
    );
    assert_eq!(map.get("KORE_AGENT").map(String::as_str), Some("claude"));
    assert_eq!(map.get("USER_CUSTOM").map(String::as_str), Some("ok123"));

    let osc_tok = map
        .get("KORE_OSC7577_TOKEN")
        .expect("KORE_OSC7577_TOKEN must be injected");
    assert!(!osc_tok.is_empty());
    assert_eq!(
        map.get("OSC7577_TOKEN").map(String::as_str),
        Some(osc_tok.as_str()),
        "OSC7577_TOKEN compatibility alias must match KORE_OSC7577_TOKEN"
    );

    // Zero daemon bearer secret leak anywhere in child environment!
    assert!(
        !raw_env.contains(daemon_secret),
        "daemon auth token leaked into child env!"
    );
    assert!(!map.contains_key("KORE_TOKEN"));

    // Split the pane -> new split PTY MUST inherit the exact same KORE_WINDOW & KORE_SESSION!
    let split_env_file = rdir.join("split_env.txt");
    let (_, r_att) = ws_call(
        &mut sink,
        &mut stream,
        "att-env",
        "session.attach",
        json!({ "session_id": sid }),
    )
    .await;
    assert!(r_att["error"].is_null());
    let (_, r_split) = ws_call(
        &mut sink,
        &mut stream,
        "sp-env",
        "session.new_split",
        json!({
            "session_id": sid,
            "direction": "horizontal",
            "side": "after",
            "layout": {
                "block": {
                    "flavor": "kore.terminal.shell",
                    "label": "split-pane",
                    "options": {
                        "command": ["/bin/sh", "-c", format!("env > {}; sleep 15", split_env_file.display())],
                        "agent": "agy"
                    }
                }
            }
        }),
    )
    .await;
    assert!(r_split["error"].is_null(), "session.new_split failed: {r_split}");
    let split_bid = r_split["payload"]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut split_raw = String::new();
    while Instant::now() < deadline {
        if let Ok(s) = fs::read_to_string(&split_env_file) {
            if s.contains("KORE_BLOCK=") {
                split_raw = s;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let smap: HashMap<String, String> = split_raw
        .lines()
        .filter_map(|line| line.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    assert_eq!(smap.get("KORE_SESSION").map(String::as_str), Some(sid.as_str()));
    assert_eq!(smap.get("KORE_WINDOW").map(String::as_str), Some(wid.as_str()));
    assert_eq!(smap.get("KORE_BLOCK").map(String::as_str), Some(split_bid.as_str()));
    assert_eq!(smap.get("KORE_AGENT").map(String::as_str), Some("agy"));
    assert!(!split_raw.contains(daemon_secret));
}

#[tokio::test]
async fn e2e_osc7501_and_osc7577_block_events_and_rpcs() {
    let rdir = temp_dir("osc");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-osc-e2e";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());

    let (mut sink, mut stream, _) = ws_connect_and_hello(addr, token, "inst-osc-1").await;

    // Create a session with an interactive shell and attach to receive its block_events.
    let (_, r_create) = ws_call(
        &mut sink,
        &mut stream,
        "c1",
        "session.create",
        json!({
            "label": "osc-sess",
            "initial_windows": [{
                "window_label": "main",
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "label": "agent-pane",
                        "options": { "command": ["/bin/sh"] }
                    }
                }
            }]
        }),
    )
    .await;
    assert!(r_create["error"].is_null(), "session.create: {r_create}");
    let sid = r_create["payload"]["session_id"].as_str().unwrap().to_string();
    let bid = r_create["payload"]["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();

    let (_, r_att) = ws_call(
        &mut sink,
        &mut stream,
        "att1",
        "session.attach",
        json!({ "session_id": sid }),
    )
    .await;
    assert!(r_att["error"].is_null(), "session.attach: {r_att}");

    // 1. Emit OSC 7501 working -> verify `program_status_changed` block_event AND RPC!
    let osc_work = format_osc7501(
        "task/1",
        "working",
        None,
        Some(55),
        Some("claude"),
        Some("Edit"),
        Some("Patching rpc.rs"),
    );
    let write_cmd = format!(
        "printf '{}' \n",
        osc_work.replace('\x1b', "\\033")
    );
    let (evs1, r_w1) = ws_call(
        &mut sink,
        &mut stream,
        "w1",
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": write_cmd },
            "client_seq": 1
        }),
    )
    .await;
    assert!(r_w1["error"].is_null(), "write failed: {r_w1}");
    assert!(r_w1["payload"]["bytes_written"].as_u64().unwrap() > 0);

    let be_status = wait_for_block_event(&mut stream, &evs1, &bid, "program_status_changed", 5).await;
    assert_eq!(be_status.creator_name, TERMINAL_CREATOR);
    let parsed_ev = be_status.terminal().expect("supported").expect("valid payload");
    match parsed_ev {
        TerminalEvent::ProgramStatusChanged(ps) => {
            assert_eq!(ps.id, "task/1");
            assert_eq!(ps.record.state, "working");
            assert_eq!(ps.record.progress, Some(55));
            assert_eq!(ps.record.app.as_deref(), Some("claude"));
            assert_eq!(ps.record.msg.as_deref(), Some("Patching rpc.rs"));
        }
        other => panic!("unexpected terminal event: {other:?}"),
    }

    // Query `kore.terminal.program_status` AND `com.superlogical.terminal.program_status` alias
    let (_, r_ps) = ws_call(
        &mut sink,
        &mut stream,
        "ps1",
        "kore.terminal.program_status",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert!(r_ps["error"].is_null(), "program_status: {r_ps}");
    assert_eq!(r_ps["payload"]["activity"], "working");
    assert_eq!(r_ps["payload"]["records"][0]["id"], "task/1");

    let (_, r_ps_rex) = ws_call(
        &mut sink,
        &mut stream,
        "ps2",
        "com.superlogical.terminal.program_status",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert!(r_ps_rex["error"].is_null(), "rex alias program_status: {r_ps_rex}");
    assert_eq!(r_ps_rex["payload"]["records"][0]["state"], "working");

    // 2. Clear OSC 7501 -> verify `program_status_removed` block_event!
    let osc_clear = format_osc7501("task/1", "clear", None, None, None, None, None);
    let clear_cmd = format!("printf '{}'\n", osc_clear.replace('\x1b', "\\033"));
    let (evs2, _) = ws_call(
        &mut sink,
        &mut stream,
        "w2",
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": clear_cmd },
            "client_seq": 2
        }),
    )
    .await;
    let be_removed = wait_for_block_event(&mut stream, &evs2, &bid, "program_status_removed", 5).await;
    match be_removed.terminal().unwrap().unwrap() {
        TerminalEvent::ProgramStatusRemoved(rem) => {
            assert_eq!(rem.ids, vec!["task/1".to_string()]);
            assert_eq!(rem.reason, "clear");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // 3. Emit signed OSC 7577 record using the shell's own injected `$KORE_OSC7577_TOKEN`!
    // Use a helper script in temp_dir that prints the signed OSC 7577 with HMAC-SHA256.
    // First fetch the shell's token from its env via capture, then build the signed OSC in Rust
    // and echo it from the real PTY shell!
    let tok_file = rdir.join("shell_osc_tok.txt");
    let (_, _) = ws_call(
        &mut sink,
        &mut stream,
        "w3",
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": format!("printf '%s' \"$KORE_OSC7577_TOKEN\" > {}; printf '%s' \"$$\" > {}\n", tok_file.display(), rdir.join("shell_pid.txt").display()) },
            "client_seq": 3
        }),
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut shell_tok = String::new();
    let mut shell_pid = 0u32;
    while Instant::now() < deadline {
        if let (Ok(t), Ok(p)) = (
            fs::read_to_string(&tok_file),
            fs::read_to_string(rdir.join("shell_pid.txt")),
        ) {
            if !t.is_empty() && !p.is_empty() {
                shell_tok = t;
                shell_pid = p.trim().parse().unwrap_or(0);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!shell_tok.is_empty() && shell_pid > 0);

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let osc7577 = format_osc7577_signed(
        &shell_tok,
        "cc-main",
        "claude",
        Some("Claude Session"),
        &["claude".into(), "--resume".into(), "sess-e2e-7577".into()],
        Some("/tmp"),
        shell_pid,
        now_secs,
    );
    let osc7577_cmd = format!("printf '{}'\n", osc7577.replace('\x1b', "\\033"));
    let (evs3, r_w4) = ws_call(
        &mut sink,
        &mut stream,
        "w4",
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": osc7577_cmd },
            "client_seq": 4
        }),
    )
    .await;
    assert!(r_w4["error"].is_null());

    // Verify `program_resume_changed` block_event arrived (and omits `command`!)
    let be_resume = wait_for_block_event(&mut stream, &evs3, &bid, "program_resume_changed", 5).await;
    match be_resume.terminal().unwrap().unwrap() {
        TerminalEvent::ProgramResumeChanged(pr) => {
            assert_eq!(pr.reason, "report");
            assert_eq!(pr.records.len(), 1);
            assert_eq!(pr.records[0]["id"], "cc-main");
            assert_eq!(pr.records[0]["app"], "claude");
            assert!(
                pr.records[0].get("command").is_none(),
                "program_resume_changed event must omit command: {}",
                pr.records[0]
            );
        }
        other => panic!("unexpected event: {other:?}"),
    }

    // Verify `kore.terminal.program_resume_records` RPC returns the real record!
    let (_, r_prr) = ws_call(
        &mut sink,
        &mut stream,
        "prr1",
        "kore.terminal.program_resume_records",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert!(r_prr["error"].is_null(), "program_resume_records: {r_prr}");
    let recs = r_prr["payload"]["records"].as_array().unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["program"], "claude");
    assert_eq!(recs[0]["cwd"], "/tmp");

    // 4. Emit title (OSC 2), pwd (OSC 7), bell (0x07), progress (OSC 9;4), notification (OSC 777),
    //    and child exit -> verify all v2.1 block_events!
    let osc_notif = format_osc777("KoreE2E", "Build green");
    let multi_cmd = format!(
        "printf '\\033]2;my-live-title\\007\\033]7;file://localhost/tmp\\007\\007\\033]9;4;1;75\\033\\\\{}'\n",
        osc_notif.replace('\x1b', "\\033")
    );
    let (evs4, _) = ws_call(
        &mut sink,
        &mut stream,
        "w5",
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": multi_cmd },
            "client_seq": 5
        }),
    )
    .await;

    // Collect events until we've observed title_changed, pwd_changed, bell, progress_report, desktop_notification.
    let mut seen: HashMap<String, BlockEventPayload> = HashMap::new();
    let ingest = |frame: &Value, seen_map: &mut HashMap<String, BlockEventPayload>| {
        if frame["t"] == "event" && frame["payload"]["type"] == "session_event" {
            let inner = &frame["payload"]["payload"]["event"];
            if inner["type"] == "block_event" {
                if let Ok(be) = serde_json::from_value::<BlockEventPayload>(inner["payload"].clone())
                {
                    if be.block_id.0 == bid {
                        seen_map.insert(be.name.clone(), be);
                    }
                }
            }
        }
    };
    for f in &evs4 {
        ingest(f, &mut seen);
    }
    let expected_events = [
        "title_changed",
        "pwd_changed",
        "bell",
        "progress_report",
        "desktop_notification",
    ];
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline && !expected_events.iter().all(|e| seen.contains_key(*e)) {
        if let Some(frame) = next_text_json(&mut stream, 1).await {
            ingest(&frame, &mut seen);
        }
    }
    for name in expected_events {
        let be = seen
            .get(name)
            .unwrap_or_else(|| panic!("missing block_event {name}; saw {:?}", seen.keys().collect::<Vec<_>>()));
        assert!(
            be.terminal().is_some_and(|r| r.is_ok()),
            "block_event {name} failed TerminalEvent parse: {:?}",
            be
        );
    }
    assert_eq!(seen["title_changed"].payload["title"], "my-live-title");
    assert_eq!(seen["pwd_changed"].payload["pwd"], "/tmp");
    assert_eq!(seen["progress_report"].payload["state"], "set");
    assert_eq!(seen["progress_report"].payload["progress"], 75);
    assert_eq!(seen["desktop_notification"].payload["title"], "KoreE2E");
    assert_eq!(seen["desktop_notification"].payload["body"], "Build green");

    // Trigger exit -> verify `child_exited` block_event!
    let (evs5, _) = ws_call(
        &mut sink,
        &mut stream,
        "w6",
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": "exit 7\n" },
            "client_seq": 6
        }),
    )
    .await;
    let be_exit = wait_for_block_event(&mut stream, &evs5, &bid, "child_exited", 5).await;
    assert_eq!(be_exit.payload["exit_code"], 7);
}

#[tokio::test]
async fn e2e_m4_terminal_rpcs_dedup_capture_resize_process_ephemeral_rename() {
    let rdir = temp_dir("m4rpc");
    let mut guard = common::TestRuntimeGuard::new(rdir.clone());
    let token = "tok-m4-rpc";
    let (addr, st) = spawn_daemon(token, rdir.clone()).await;
    guard.track(st.pty.clone());

    let (mut sink, mut stream, _) = ws_connect_and_hello(addr, token, "inst-m4-1").await;

    let (_, r_create) = ws_call(
        &mut sink,
        &mut stream,
        "c1",
        "session.create",
        json!({
            "label": "m4-sess",
            "initial_windows": [{
                "window_label": "w1",
                "layout": {
                    "block": {
                        "flavor": "kore.terminal.shell",
                        "label": "term-a",
                        "options": { "command": ["/bin/sh"] }
                    }
                }
            }]
        }),
    )
    .await;
    assert!(r_create["error"].is_null());
    let sid = r_create["payload"]["session_id"].as_str().unwrap().to_string();
    let bid = r_create["payload"]["initial_windows"][0]["block_ids"][0]
        .as_str()
        .unwrap()
        .to_string();

    let (_, r_att) = ws_call(
        &mut sink,
        &mut stream,
        "att1",
        "session.attach",
        json!({ "session_id": sid }),
    )
    .await;
    assert!(r_att["error"].is_null());

    // 1. `kore.terminal.write` with `client_seq` dedup (send seq=42 twice via kore.terminal.write
    //    AND once via `block.method` -> command must execute EXACTLY ONCE!)
    let counter_file = rdir.join("dedup_count.txt");
    let append_cmd = format!("echo HIT >> {}\n", counter_file.display());
    let (_, r_w1) = ws_call(
        &mut sink,
        &mut stream,
        "dw1",
        "kore.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": append_cmd },
            "client_seq": 42
        }),
    )
    .await;
    assert!(r_w1["error"].is_null(), "first write failed: {r_w1}");
    assert!(r_w1["payload"]["bytes_written"].as_u64().unwrap() > 0);

    // Duplicate on `com.superlogical.terminal.write` alias with same client_seq=42 -> bytes_written=0!
    let (_, r_w2) = ws_call(
        &mut sink,
        &mut stream,
        "dw2",
        "com.superlogical.terminal.write",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "data": append_cmd },
            "client_seq": 42
        }),
    )
    .await;
    assert!(r_w2["error"].is_null(), "dup write should succeed: {r_w2}");
    assert_eq!(r_w2["payload"]["bytes_written"], 0);

    // Duplicate via `block.method` with same client_seq=42 -> bytes_written=0!
    let (_, r_w3) = ws_call(
        &mut sink,
        &mut stream,
        "dw3",
        "block.method",
        json!({
            "session_id": sid,
            "block_id": bid,
            "method": "write",
            "args": { "data": append_cmd },
            "client_seq": 42
        }),
    )
    .await;
    assert!(r_w3["error"].is_null());
    assert_eq!(r_w3["payload"]["bytes_written"], 0);

    // 2. `kore.terminal.send_key` -> write a unique marker line + Enter!
    let (_, r_sk) = ws_call(
        &mut sink,
        &mut stream,
        "sk1",
        "kore.terminal.send_key",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "keys": ["e", "c", "h", "o", "Space", "M", "4", "_", "O", "K", "Enter"] },
            "client_seq": 43
        }),
    )
    .await;
    assert!(r_sk["error"].is_null(), "send_key failed: {r_sk}");

    // Wait for both `counter_file` and capture output to show `M4_OK`.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut captured = String::new();
    while Instant::now() < deadline {
        let (_, r_cap) = ws_call(
            &mut sink,
            &mut stream,
            "cap1",
            "kore.terminal.capture",
            json!({
                "session_id": sid,
                "block_id": bid,
                "args": { "lines": 50 }
            }),
        )
        .await;
        assert!(r_cap["error"].is_null(), "capture failed: {r_cap}");
        captured = r_cap["payload"]["content"].as_str().unwrap_or("").to_string();
        if captured.contains("M4_OK") && counter_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(captured.contains("M4_OK"), "capture missing M4_OK: {captured:?}");
    let counter_raw = fs::read_to_string(&counter_file).unwrap();
    let hit_lines: Vec<&str> = counter_raw
        .lines()
        .filter(|l| *l == "HIT")
        .collect();
    assert_eq!(hit_lines.len(), 1, "client_seq=42 must execute exactly once, got: {hit_lines:?}");

    // 3. `kore.terminal.format` with `max_bytes` pagination + `kore.terminal.blob_read`
    let (_, r_fmt) = ws_call(
        &mut sink,
        &mut stream,
        "fmt1",
        "kore.terminal.format",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "format": "text", "max_bytes": 4 }
        }),
    )
    .await;
    assert!(r_fmt["error"].is_null(), "format failed: {r_fmt}");
    if let Some(blob_id) = r_fmt["payload"]["id"].as_u64() {
        assert_eq!(r_fmt["payload"]["eof"], false);
        let first_len = r_fmt["payload"]["content"].as_str().unwrap().len();
        let (_, r_blob) = ws_call(
            &mut sink,
            &mut stream,
            "blob1",
            "kore.terminal.blob_read",
            json!({
                "session_id": sid,
                "block_id": bid,
                "args": { "id": blob_id, "offset": first_len }
            }),
        )
        .await;
        assert!(r_blob["error"].is_null(), "blob_read failed: {r_blob}");
        assert_eq!(r_blob["payload"]["eof"], true);
    }

    // 4. `kore.terminal.resize` -> verify `size_changed` block_event and `kore.terminal.size`
    let (evs_rsz, r_rsz) = ws_call(
        &mut sink,
        &mut stream,
        "rsz1",
        "kore.terminal.resize",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "columns": 132, "rows": 42, "cell_width_px": 9, "cell_height_px": 18 }
        }),
    )
    .await;
    assert!(r_rsz["error"].is_null(), "resize failed: {r_rsz}");
    assert_eq!(r_rsz["payload"]["columns"], 132);
    assert_eq!(r_rsz["payload"]["rows"], 42);
    let be_sz = wait_for_block_event(&mut stream, &evs_rsz, &bid, "size_changed", 5).await;
    assert_eq!(be_sz.payload["columns"], 132);
    assert_eq!(be_sz.payload["rows"], 42);

    let (_, r_sz) = ws_call(
        &mut sink,
        &mut stream,
        "sz1",
        "kore.terminal.size",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert!(r_sz["error"].is_null());
    assert_eq!(r_sz["payload"]["columns"], 132);
    assert_eq!(r_sz["payload"]["rows"], 42);

    // 5. `kore.terminal.process` -> live child & foreground process
    let (_, r_proc) = ws_call(
        &mut sink,
        &mut stream,
        "proc1",
        "kore.terminal.process",
        json!({ "session_id": sid, "block_id": bid }),
    )
    .await;
    assert!(r_proc["error"].is_null(), "process failed: {r_proc}");
    assert!(r_proc["payload"]["child"]["pid"].as_i64().unwrap() > 1);
    assert!(r_proc["payload"]["foreground"]["pid"].as_i64().unwrap() > 1);
    assert!(r_proc["payload"]["last_exit"].is_null());

    // 6. `kore.terminal.set_ephemeral`
    let (_, r_eph) = ws_call(
        &mut sink,
        &mut stream,
        "eph1",
        "kore.terminal.set_ephemeral",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "ephemeral": true }
        }),
    )
    .await;
    assert!(r_eph["error"].is_null(), "set_ephemeral failed: {r_eph}");
    assert!(st.pty.get_block(&bid).unwrap().ephemeral);

    let (_, r_eph2) = ws_call(
        &mut sink,
        &mut stream,
        "eph2",
        "kore.terminal.set_ephemeral",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "ephemeral": false }
        }),
    )
    .await;
    assert!(r_eph2["error"].is_null());
    assert!(!st.pty.get_block(&bid).unwrap().ephemeral);

    // 7. `kore.terminal.rename` -> updates label in object_model + title_changed block_event!
    let (evs_ren, r_ren) = ws_call(
        &mut sink,
        &mut stream,
        "ren1",
        "kore.terminal.rename",
        json!({
            "session_id": sid,
            "block_id": bid,
            "args": { "label": "builder-pane" }
        }),
    )
    .await;
    assert!(r_ren["error"].is_null(), "rename failed: {r_ren}");
    assert_eq!(r_ren["payload"]["label"], "builder-pane");
    let be_title = wait_for_block_event(&mut stream, &evs_ren, &bid, "title_changed", 5).await;
    assert_eq!(be_title.payload["title"], "builder-pane");
}

#[test]
fn e2e_agent_skill_and_hook_install_status_uninstall_idempotency() {
    let home = temp_dir("home-agents");

    // Seed pre-existing user settings & foreign SKILL.md to verify non-destructive merging!
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(
        home.join(".claude/settings.json"),
        serde_json::to_string_pretty(&json!({
            "model": "sonnet",
            "hooks": {
                "SessionStart": [{"hooks": [{"type": "command", "command": "echo keep-me-start"}]}],
                "Stop": [{"hooks": [{"type": "command", "command": "echo keep-me-stop"}]}]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::create_dir_all(home.join(".gemini/skills/kore")).unwrap();
    fs::write(
        home.join(".gemini/skills/kore/SKILL.md"),
        "---\nname: kore\n---\nuser custom gemini skill\n",
    )
    .unwrap();

    // 1. Install across all core agents (`--agent all`: claude, codex, opencode, pi, agy, gemini) without --force
    let r1 = install_agent_integrations(&home, Some("all"), false, true, true).unwrap();
    // Shared skill (.agents/skills/kore/SKILL.md) deduplicated once + claude + agy (.gemini/config/skills) + gemini = 4 skill paths
    assert_eq!(r1.skills.len(), 4, "expected 4 deduplicated skill paths: {:?}", r1.skills);
    assert_eq!(r1.hooks.len(), 4, "expected 4 hook-supporting agents installed: {:?}", r1.hooks);
    assert!(home.join(".gemini/config/skills/kore/SKILL.md").exists());
    assert!(home.join(".gemini/config/hooks.json").exists());
    for h in r1.hooks.iter().filter(|h| h.status != "unsupported") {
        assert_eq!(h.status, "installed", "unexpected hook status: {h:?}");
    }

    // claude & shared (.agents) skills installed; gemini foreign skill was protected!
    let gemini_skill = r1.skills.iter().find(|s| s.agent == "gemini").unwrap();
    assert!(
        gemini_skill.status.starts_with("conflict (foreign"),
        "foreign gemini skill should be protected: {:?}",
        gemini_skill
    );
    assert!(
        fs::read_to_string(home.join(".gemini/skills/kore/SKILL.md"))
            .unwrap()
            .contains("user custom gemini skill")
    );
    assert!(home.join(".agents/skills/kore/SKILL.md").exists());

    // 2. Force-install gemini skill, then check status across all 6 core agents -> skills current, supported hooks current!
    let r_gem = install_agent_integrations(&home, Some("gemini"), true, true, true).unwrap();
    assert_eq!(r_gem.skills[0].status, "installed");
    assert_eq!(r_gem.hooks[0].status, "current");

    let st1 = inspect_agent_integrations(&home, Some("all"), true, true).unwrap();
    assert_eq!(st1.skills.len(), 6);
    assert_eq!(st1.hooks.len(), 6);
    assert!(st1.skills.iter().all(|s| s.status == "current"), "{st1:?}");
    assert!(
        st1.hooks
            .iter()
            .filter(|h| h.status != "unsupported")
            .all(|h| h.status == "current"),
        "{st1:?}"
    );

    // 3. Re-running install is completely idempotent (`current`, no duplicate hook entries).
    let r2 = install_agent_integrations(&home, Some("all"), false, true, true).unwrap();
    assert!(r2.skills.iter().all(|s| s.status == "current"));
    assert!(
        r2.hooks
            .iter()
            .filter(|h| h.status != "unsupported")
            .all(|h| h.status == "current")
    );

    let claude_json: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(claude_json["model"], "sonnet");
    assert_eq!(claude_json["hooks"]["SessionStart"].as_array().unwrap().len(), 2);
    assert_eq!(claude_json["hooks"]["Stop"].as_array().unwrap().len(), 2);
    assert_eq!(claude_json["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
    assert_eq!(claude_json["hooks"]["PostToolUse"].as_array().unwrap().len(), 1);
    assert_eq!(claude_json["hooks"]["Notification"].as_array().unwrap().len(), 1);
    assert_eq!(claude_json["hooks"]["PreToolUse"][0]["matcher"], "");
    assert_eq!(claude_json["hooks"]["PostToolUse"][0]["matcher"], "");
    assert_eq!(claude_json["hooks"]["Notification"][0]["matcher"], "");

    // Verify codex config.toml has features.codex_hooks = true and hooks.json has 0600 permissions
    let codex_cfg = fs::read_to_string(home.join(".codex/config.toml")).unwrap();
    assert!(codex_cfg.contains("codex_hooks = true"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(home.join(".codex/hooks.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "codex hooks.json must be mode 0600");
    }

    // 4. Verify `build_hook_event_osc` produces valid OSC 7501 + signed OSC 7577 for claude/codex/agy/gemini
    for agent in ["claude", "codex", "agy", "gemini"] {
        let osc = build_hook_event_osc(
            agent,
            "pre-tool-use",
            Some(&json!({ "tool_name": "Edit", "session_id": "s-123", "cwd": "/tmp" })),
            Some("tok-hmac-test"),
            std::process::id(),
            Some("/tmp"),
        );
        assert!(osc.contains("\x1b]7501;"), "{agent} missing OSC 7501");
        assert!(osc.contains(&format!("app={agent}")), "{agent} missing app");
        assert!(osc.contains("\x1b]7577;"), "{agent} missing OSC 7577");
        let title_b64 = B64.encode("Edit");
        assert!(osc.contains(&format!("title={title_b64}")), "{agent} missing base64 title");
    }

    // 5. Uninstall across all core agents -> removes Kore entries cleanly, preserves user hooks!
    let u1 = uninstall_agent_integrations(&home, Some("all"), false, true, true).unwrap();
    assert!(u1.skills.iter().all(|s| s.status == "removed"));
    assert!(
        u1.hooks
            .iter()
            .filter(|h| h.status != "unsupported")
            .all(|h| h.status == "removed")
    );

    let claude_after: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(claude_after["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
    assert_eq!(
        claude_after["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "echo keep-me-start"
    );
    assert_eq!(claude_after["hooks"]["Stop"].as_array().unwrap().len(), 1);
    assert_eq!(
        claude_after["hooks"]["Stop"][0]["hooks"][0]["command"],
        "echo keep-me-stop"
    );

    let st2 = inspect_agent_integrations(&home, Some("all"), true, true).unwrap();
    assert!(st2.skills.iter().all(|s| s.status == "missing"));
    assert!(
        st2.hooks
            .iter()
            .filter(|h| h.status != "unsupported")
            .all(|h| h.status == "missing")
    );

    // Second uninstall is idempotent no-op!
    let u2 = uninstall_agent_integrations(&home, Some("all"), false, true, true).unwrap();
    assert!(
        u2.hooks
            .iter()
            .filter(|h| h.status != "unsupported")
            .all(|h| h.status == "absent")
    );

    let _ = fs::remove_dir_all(&home);
}
