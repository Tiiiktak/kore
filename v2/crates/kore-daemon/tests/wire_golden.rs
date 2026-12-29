//! P0 golden snapshot harness for the daemon wire contract and object model v1.
//!
//! Snapshots:
//! - Protocol / wire constants, frame types, subprotocols, creator names,
//!   limits, and control-message name lists (`tests/golden/protocol_constants.json`).
//! - `object_model.json` schema v1 serialization of a fresh and a canonical
//!   store, the projected `session.view`, and canonical control frames
//!   (`tests/golden/object_model_v1.json`).
//! - The key shape and catalog of `help.all`
//!   (`tests/golden/help_all_shape.json`).
//!
//! No daemon process, socket, port, or persistent state is used. The welcome
//! frame is produced by the in-process `EventBus::accept_hello` handshake;
//! random client IDs and reconnect tokens are replaced with stable placeholders.
//!
//! Regenerate committed goldens after an intentional contract change:
//!
//! ```text
//! KORE_UPDATE_GOLDEN=1 cargo test -p kore-daemon --test wire_golden
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use kore_daemon::api::schema::build_help_all;
use kore_daemon::auth::AuthContext;
use kore_daemon::event_bus::EventBus;
use kore_daemon::ws::outbox::{PriorityOutbox, WsFrame};
use kore_proto::object_model::{
    BlockEntity, BlockId, BlockView, ClientFrame, ClientId, ClientKind, ClientSelfInfo,
    ControlHello, ControlWelcome, Event, EventFrame, HostId, HostsChangedPayload, LayerEntity,
    LayerId, LayerKind, Limits, NodeId, ObjectModelStore, Platform, RequestFrame, ResponseFrame,
    SessionEntity, SessionId, SessionView, SplitDirection, SplitId, TreeNode, WelcomeClient,
    WindowEntity, WindowId, BOOTSTRAP_DATA_TICKET_KINDS_MAX, BROWSER_CREATOR, BROWSER_FLAVOR,
    CLIENT_GRACE_SECS, CLIENT_LABEL_MAX_BYTES, CONTROL_PROTOCOL, DATA_REF_TERMINAL,
    DATA_TICKET_TTL_MS, EVENT_BACKLOG_MAX_BYTES, FEATURE_FEDERATION, FEATURE_SNAPSHOT_GHOSTTY_V1,
    FILE_CREATOR, FILE_FLAVOR, FULL_RECT, IDEMPOTENCY_KEY_MAX_BYTES, IDEMPOTENCY_TTL_SECS,
    ID_SUFFIX_MAX_HEX, ID_SUFFIX_MIN_HEX, INSTANCE_ID_MAX_BYTES, KORE_API_MIN_REVISION,
    KORE_API_REVISION, LABEL_MAX_CHARS, MAX_MESSAGE_BYTES, PANEL_CONFIG_MAX_BYTES, PANEL_CREATOR,
    REMOVED_V2_0_CLIENT_MESSAGES, REMOVED_V2_0_SERVER_MESSAGES, RETAINED_V2_0_SERVER_MESSAGES,
    REVISION_FLUSH_EVERY, REVISION_RESTORE_JUMP, REX_TERMINAL_CREATOR, SHORT_ID_HEX_DIGITS,
    STORE_SCHEMA_VERSION, SUBPROTOCOL_BYTES, SUBPROTOCOL_TERMINAL_SSP, SUBPROTOCOL_TERMINAL_WS,
    TERMINAL_CREATOR, TERMINAL_SHELL_FLAVOR, UNDO_HOLD_SECS,
};
use kore_proto::wire::{self, frame_flags, FrameType};
use kore_proto::{API_REVISION, PROTOCOL_VERSION};
use serde_json::{json, Value};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn update_golden() -> bool {
    matches!(
        std::env::var("KORE_UPDATE_GOLDEN").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE") | Ok("yes")
    )
}

fn clip(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...<truncated>");
        out
    }
}

fn first_diff(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    match (expected, actual) {
        (Value::Object(eo), Value::Object(ao)) => {
            let keys: BTreeSet<&String> = eo.keys().chain(ao.keys()).collect();
            for key in keys {
                match (eo.get(key), ao.get(key)) {
                    (Some(ev), Some(av)) => {
                        if let Some(d) = first_diff(ev, av, &format!("{path}.{key}")) {
                            return Some(d);
                        }
                    }
                    (Some(_), None) => return Some(format!("{path}.{key}: missing in actual")),
                    (None, Some(_)) => return Some(format!("{path}.{key}: unexpected in actual")),
                    (None, None) => {}
                }
            }
            None
        }
        (Value::Array(ea), Value::Array(aa)) => {
            for i in 0..ea.len().max(aa.len()) {
                match (ea.get(i), aa.get(i)) {
                    (Some(ev), Some(av)) => {
                        if let Some(d) = first_diff(ev, av, &format!("{path}[{i}]")) {
                            return Some(d);
                        }
                    }
                    _ => {
                        return Some(format!(
                            "{path}: array length differs, expected {}, actual {}",
                            ea.len(),
                            aa.len()
                        ));
                    }
                }
            }
            None
        }
        (Value::String(es), Value::String(as_)) => {
            if es == as_ {
                None
            } else {
                Some(format!(
                    "{path}: expected {:?}, actual {:?}",
                    clip(es, 300),
                    clip(as_, 300)
                ))
            }
        }
        _ => {
            if expected != actual {
                Some(format!(
                    "{path}: expected {}, actual {}",
                    clip(&expected.to_string(), 300),
                    clip(&actual.to_string(), 300)
                ))
            } else {
                None
            }
        }
    }
}

fn assert_golden_json(path: &Path, actual: &Value) {
    let pretty = format!("{}\n", serde_json::to_string_pretty(actual).unwrap());
    if update_golden() {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, &pretty).unwrap();
        eprintln!("[golden] updated {}", path.display());
        return;
    }
    let raw = fs::read_to_string(path).unwrap_or_else(|e| {
        panic!(
            "golden file {} is missing or unreadable: {e}\n\
             Generate it with: KORE_UPDATE_GOLDEN=1 cargo test -p kore-daemon --test wire_golden",
            path.display()
        )
    });
    let expected: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("golden file {} is invalid JSON: {e}", path.display()));
    if &expected != actual {
        let detail = first_diff(&expected, actual, "$").unwrap_or_else(|| "(values differ)".into());
        panic!(
            "golden mismatch in {}\n{detail}\n\
             If this change is intentional, regenerate with:\n\
             KORE_UPDATE_GOLDEN=1 cargo test -p kore-daemon --test wire_golden",
            path.display()
        );
    }
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut keys: Vec<String> = v
        .as_object()
        .unwrap_or_else(|| panic!("expected JSON object for key enumeration, got {v}"))
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

fn canonical_ids() -> (HostId, NodeId) {
    (
        HostId("00000000-0000-4000-8000-000000000001".into()),
        NodeId("01960000-0000-7000-8000-000000000001".into()),
    )
}

fn canonical_ids_json() -> Value {
    let (host, node) = canonical_ids();
    json!({ "host_id": host.0, "node_id": node.0 })
}

/// Minimal canonical `object_model.json` v1 store: one session, one window,
/// one tiled layer with a vertical split, a terminal block, and a file panel.
fn canonical_store() -> ObjectModelStore {
    let (host_id, node_id) = canonical_ids();
    let session_id = SessionId::new("session:01960000-0000-7000-8000-000000000010");
    let window_id = WindowId::new("window:01960000-0000-7000-8000-000000000020");
    let layer_id = LayerId::new("layer:01960000-0000-7000-8000-000000000021");
    let split_id = SplitId::new("split:01960000-0000-7000-8000-000000000022");
    let terminal_block_id = BlockId::new("block:01960000-0000-7000-8000-000000000031");
    let file_block_id = BlockId::new("block:01960000-0000-7000-8000-000000000032");

    let root = TreeNode::Split {
        split_id,
        direction: SplitDirection::Vertical,
        ratio: 0.6,
        before: Box::new(TreeNode::Block {
            block_id: terminal_block_id.clone(),
        }),
        after: Box::new(TreeNode::Block {
            block_id: file_block_id.clone(),
        }),
    };
    let layer = LayerEntity {
        layer_id: layer_id.clone(),
        kind: LayerKind::Tiled,
        bounds: FULL_RECT,
        state: None,
        root: Some(root),
        last_focused_block_id: Some(terminal_block_id.clone()),
    };
    let window = WindowEntity {
        window_id: window_id.clone(),
        label: "main".into(),
        layers: vec![layer],
        focused_block_id: Some(terminal_block_id.clone()),
        tiled_zoomed_block_id: None,
        zoomed_block_id: None,
        layer_focus_order: vec![layer_id],
    };
    let session = SessionEntity {
        session_id: session_id.clone(),
        label: "dev".into(),
        auto_label: "Session 00000010".into(),
        revision: 1,
        active_window_id: Some(window_id),
        windows: vec![window],
        detached_block_ids: Vec::new(),
    };

    let terminal_block = BlockEntity {
        block_id: terminal_block_id,
        session_id: session_id.clone(),
        label: "shell".into(),
        creator_name: TERMINAL_CREATOR.into(),
        flavor: TERMINAL_SHELL_FLAVOR.into(),
        host_id: host_id.clone(),
        node_id: Some(node_id.clone()),
        legacy_node_ip: None,
        options: None,
        panel_config: None,
        created_at_ms: 1_700_000_000_000,
        last_exit: None,
    };
    let file_block = BlockEntity {
        block_id: file_block_id,
        session_id,
        label: "preview".into(),
        creator_name: FILE_CREATOR.into(),
        flavor: FILE_FLAVOR.into(),
        host_id: host_id.clone(),
        node_id: Some(node_id.clone()),
        legacy_node_ip: None,
        options: None,
        panel_config: Some(json!({ "path": "/srv/demo" })),
        created_at_ms: 1_700_000_000_001,
        last_exit: None,
    };

    let store = ObjectModelStore {
        schema: STORE_SCHEMA_VERSION,
        host_id,
        node_id,
        sessions: vec![session],
        blocks: vec![terminal_block, file_block],
    };
    store
        .check_invariants()
        .expect("canonical store must satisfy object-model invariants");
    store
}

fn canonical_session_view(store: &ObjectModelStore) -> SessionView {
    let session = &store.sessions[0];
    let blocks = &store.blocks;
    session.view(&|block_id| {
        let b = blocks
            .iter()
            .find(|b| &b.block_id == block_id)
            .expect("placed block exists in canonical store");
        BlockView {
            block_id: b.block_id.clone(),
            label: b.label.clone(),
            creator_name: b.creator_name.clone(),
            flavor: b.flavor.clone(),
            host_id: b.host_id.clone(),
            owner: None,
            reachable: None,
            node_id: b.node_id.clone(),
            panel_config: b.panel_config.clone(),
        }
    })
}

fn canonical_hello() -> ControlHello {
    ControlHello {
        api_revision: Some(KORE_API_REVISION),
        api_min_revision: Some(KORE_API_MIN_REVISION),
        reconnect_token: None,
        last_seq: None,
        client: Some(ClientSelfInfo {
            kind: Some(ClientKind::Cli),
            platform: Some(Platform::Linux),
            name: Some("kore-golden".into()),
            version: Some("0.8.4".into()),
            label: Some("golden-client".into()),
            instance_id: Some("golden-instance-0001".into()),
        }),
        features: vec![FEATURE_SNAPSHOT_GHOSTTY_V1.into()],
        vt_abi: Some("libghostty-vt-1.1".into()),
    }
}

fn minimal_welcome() -> ControlWelcome {
    let (host_id, node_id) = canonical_ids();
    ControlWelcome {
        protocol: CONTROL_PROTOCOL.into(),
        api_revision: KORE_API_REVISION,
        api_server_revision: Some(KORE_API_REVISION),
        api_min_revision: KORE_API_MIN_REVISION,
        limits: Limits::default(),
        client: WelcomeClient {
            id: ClientId::new("client:01960000-0000-7000-8000-000000000099"),
            reconnect_token: "golden-token".into(),
            resumed: false,
            replayed: None,
            next_seq: None,
        },
        host_id,
        node_id: Some(node_id),
        boot_id: "boot-golden".into(),
        carriers: Vec::new(),
        features: vec![
            FEATURE_FEDERATION.into(),
            FEATURE_SNAPSHOT_GHOSTTY_V1.into(),
        ],
    }
}

fn tag_of(frame: &Value) -> String {
    frame
        .get("t")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("control frame missing string `t` tag: {frame}"))
        .to_string()
}

#[test]
fn wire_protocol_constants_golden() {
    let frame_types: Vec<Value> = (0u8..=15)
        .filter_map(|raw| {
            FrameType::from_u8(raw).map(|ft| json!({ "value": raw, "name": format!("{ft:?}") }))
        })
        .collect();
    assert_eq!(frame_types.len(), 9, "expected 9 known binary frame types");

    let hello_frame = serde_json::to_value(ClientFrame::Hello(ControlHello::default())).unwrap();
    let request_frame = serde_json::to_value(ClientFrame::Request(RequestFrame {
        id: "req-1".into(),
        method: "session.list".into(),
        payload: None,
    }))
    .unwrap();
    let welcome_frame = serde_json::to_value(kore_proto::object_model::ServerFrame::Welcome(
        minimal_welcome(),
    ))
    .unwrap();
    let response_frame = serde_json::to_value(kore_proto::object_model::ServerFrame::Response(
        ResponseFrame {
            id: "req-1".into(),
            seq: 1,
            payload: Some(json!({ "sessions": [] })),
            error: None,
        },
    ))
    .unwrap();
    let event_frame =
        serde_json::to_value(kore_proto::object_model::ServerFrame::Event(EventFrame {
            seq: 1,
            payload: Event::HostsChanged(HostsChangedPayload {
                hash: "golden-hash".into(),
            }),
        }))
        .unwrap();

    let golden = json!({
        "format": 1,
        "version": {
            "PROTOCOL_VERSION": PROTOCOL_VERSION,
            "API_REVISION": API_REVISION,
            "CONTROL_PROTOCOL": CONTROL_PROTOCOL,
            "KORE_API_REVISION": KORE_API_REVISION,
            "KORE_API_MIN_REVISION": KORE_API_MIN_REVISION,
            "STORE_SCHEMA_VERSION": STORE_SCHEMA_VERSION,
        },
        "wire": {
            "WIRE_VERSION": wire::WIRE_VERSION,
            "HEADER_LEN": wire::HEADER_LEN,
            "frame_types": frame_types,
            "frame_flags": {
                "NONE": frame_flags::NONE,
                "ZLIB_COMPRESSED": frame_flags::ZLIB_COMPRESSED,
                "PONG_REPLY": frame_flags::PONG_REPLY,
            },
            "bytes_frame": {
                "DATA": kore_proto::object_model::bytes_frame::DATA,
                "END": kore_proto::object_model::bytes_frame::END,
                "CREDIT": kore_proto::object_model::bytes_frame::CREDIT,
                "MAX_CHUNK": kore_proto::object_model::bytes_frame::MAX_CHUNK,
                "INITIAL_CREDIT": kore_proto::object_model::bytes_frame::INITIAL_CREDIT,
            },
            "daemon_ws_ftypes": {
                "WIRE_VERSION": kore_daemon::ws::WIRE_VERSION,
                "HEADER_LEN": kore_daemon::ws::HEADER_LEN,
                "FTYPE_TERM_DATA": kore_daemon::ws::FTYPE_TERM_DATA,
                "FTYPE_TERM_VIEWPORT": kore_daemon::ws::FTYPE_TERM_VIEWPORT,
                "FTYPE_TERM_INPUT": kore_daemon::ws::FTYPE_TERM_INPUT,
                "FTYPE_TERM_RESIZE": kore_daemon::ws::FTYPE_TERM_RESIZE,
                "FTYPE_TERM_RESUME_ACK": kore_daemon::ws::FTYPE_TERM_RESUME_ACK,
                "FTYPE_TERM_SCROLLBACK": kore_daemon::ws::FTYPE_TERM_SCROLLBACK,
                "FTYPE_TERM_SCROLLBACK_REQ": kore_daemon::ws::FTYPE_TERM_SCROLLBACK_REQ,
                "FTYPE_TERM_EVENT": kore_daemon::ws::FTYPE_TERM_EVENT,
                "FTYPE_PING_PONG": kore_daemon::ws::FTYPE_PING_PONG,
                "FTYPE_BYTES_DATA": kore_daemon::ws::FTYPE_BYTES_DATA,
                "FTYPE_BYTES_END": kore_daemon::ws::FTYPE_BYTES_END,
                "FTYPE_BYTES_CREDIT": kore_daemon::ws::FTYPE_BYTES_CREDIT,
            },
        },
        "subprotocols": {
            "data_ref_terminal": DATA_REF_TERMINAL,
            "terminal_ws": SUBPROTOCOL_TERMINAL_WS,
            "terminal_ssp": SUBPROTOCOL_TERMINAL_SSP,
            "bytes": SUBPROTOCOL_BYTES,
        },
        "features": {
            "FEATURE_FEDERATION": FEATURE_FEDERATION,
            "FEATURE_SNAPSHOT_GHOSTTY_V1": FEATURE_SNAPSHOT_GHOSTTY_V1,
        },
        "creators": {
            "TERMINAL_CREATOR": TERMINAL_CREATOR,
            "TERMINAL_SHELL_FLAVOR": TERMINAL_SHELL_FLAVOR,
            "FILE_CREATOR": FILE_CREATOR,
            "FILE_FLAVOR": FILE_FLAVOR,
            "BROWSER_CREATOR": BROWSER_CREATOR,
            "BROWSER_FLAVOR": BROWSER_FLAVOR,
            "PANEL_CREATOR": PANEL_CREATOR,
            "REX_TERMINAL_CREATOR": REX_TERMINAL_CREATOR,
        },
        "control_messages": {
            "retained_v2_0_server_messages": RETAINED_V2_0_SERVER_MESSAGES,
            "removed_v2_0_client_messages": REMOVED_V2_0_CLIENT_MESSAGES,
            "removed_v2_0_server_messages": REMOVED_V2_0_SERVER_MESSAGES,
            "envelope_tags": {
                "client_hello": tag_of(&hello_frame),
                "client_request": tag_of(&request_frame),
                "server_welcome": tag_of(&welcome_frame),
                "server_response": tag_of(&response_frame),
                "server_event": tag_of(&event_frame),
            },
        },
        "limits": {
            "LABEL_MAX_CHARS": LABEL_MAX_CHARS,
            "CLIENT_LABEL_MAX_BYTES": CLIENT_LABEL_MAX_BYTES,
            "SHORT_ID_HEX_DIGITS": SHORT_ID_HEX_DIGITS,
            "ID_SUFFIX_MIN_HEX": ID_SUFFIX_MIN_HEX,
            "ID_SUFFIX_MAX_HEX": ID_SUFFIX_MAX_HEX,
            "EVENT_BACKLOG_MAX_BYTES": EVENT_BACKLOG_MAX_BYTES,
            "MAX_MESSAGE_BYTES": MAX_MESSAGE_BYTES,
            "CLIENT_GRACE_SECS": CLIENT_GRACE_SECS,
            "UNDO_HOLD_SECS": UNDO_HOLD_SECS,
            "DATA_TICKET_TTL_MS": DATA_TICKET_TTL_MS,
            "BOOTSTRAP_DATA_TICKET_KINDS_MAX": BOOTSTRAP_DATA_TICKET_KINDS_MAX,
            "IDEMPOTENCY_KEY_MAX_BYTES": IDEMPOTENCY_KEY_MAX_BYTES,
            "IDEMPOTENCY_TTL_SECS": IDEMPOTENCY_TTL_SECS,
            "REVISION_RESTORE_JUMP": REVISION_RESTORE_JUMP,
            "REVISION_FLUSH_EVERY": REVISION_FLUSH_EVERY,
            "PANEL_CONFIG_MAX_BYTES": PANEL_CONFIG_MAX_BYTES,
            "INSTANCE_ID_MAX_BYTES": INSTANCE_ID_MAX_BYTES,
        },
    });
    assert_golden_json(&golden_dir().join("protocol_constants.json"), &golden);
}

#[tokio::test]
async fn wire_object_model_v1_golden() {
    let (host_id, node_id) = canonical_ids();

    // Fresh store serialization.
    let fresh = ObjectModelStore::new(host_id.clone(), node_id.clone());
    let fresh_json = serde_json::to_value(&fresh).unwrap();
    let fresh_roundtrip: ObjectModelStore = serde_json::from_value(fresh_json.clone()).unwrap();
    assert_eq!(fresh_roundtrip, fresh, "fresh store must round-trip");

    // Canonical populated store serialization.
    let store = canonical_store();
    let store_json = serde_json::to_value(&store).unwrap();
    let store_roundtrip: ObjectModelStore = serde_json::from_value(store_json.clone()).unwrap();
    assert_eq!(store_roundtrip, store, "canonical store must round-trip");

    // Projected session.view snapshot.
    let view = canonical_session_view(&store);
    let view_json = serde_json::to_value(&view).unwrap();
    let view_roundtrip: SessionView = serde_json::from_value(view_json.clone()).unwrap();
    assert_eq!(view_roundtrip, view, "session view must round-trip");

    // Canonical client hello frame.
    let hello = canonical_hello();
    let hello_json = serde_json::to_value(ClientFrame::Hello(hello.clone())).unwrap();

    // Real in-process v2.1 handshake: hello -> welcome over the daemon EventBus.
    let bus = EventBus::new();
    let (tx, mut rx) = PriorityOutbox::with_backlog_limit(EVENT_BACKLOG_MAX_BYTES);
    let auth = AuthContext::local_current_user(None);
    let handshake = bus
        .accept_hello(hello, &auth, &tx, &host_id, &node_id, "boot-golden")
        .expect("canonical hello must be accepted");
    let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("welcome frame timed out")
        .expect("welcome frame receiver closed");
    let WsFrame::Text(welcome_text) = frame else {
        panic!("expected a text welcome frame, got {frame:?}");
    };
    let mut welcome_json: Value =
        serde_json::from_str(&welcome_text).expect("welcome frame must be JSON");

    // Normalize the server-minted random client ID and reconnect token.
    let has_nested_welcome = welcome_json
        .as_object()
        .is_some_and(|o| o.contains_key("welcome"));
    let body = if has_nested_welcome {
        welcome_json
            .pointer_mut("/welcome")
            .and_then(Value::as_object_mut)
            .expect("welcome payload must be an object")
    } else {
        welcome_json
            .as_object_mut()
            .expect("welcome frame must be an object")
    };
    let client = body
        .get_mut("client")
        .and_then(Value::as_object_mut)
        .expect("welcome payload must contain a client object");
    assert_eq!(
        client.get("id").and_then(Value::as_str),
        Some(handshake.client_id.as_str()),
        "welcome client.id must match the handshake client"
    );
    assert!(
        client
            .get("reconnect_token")
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty()),
        "welcome reconnect_token must be non-empty"
    );
    client.insert("id".into(), json!("<client_id>"));
    client.insert("reconnect_token".into(), json!("<reconnect_token>"));

    // Representative response frame (fixed IDs, no randomness).
    let response_json = serde_json::to_value(kore_proto::object_model::ServerFrame::Response(
        ResponseFrame {
            id: "req-1".into(),
            seq: 1,
            payload: Some(json!({ "ok": true })),
            error: None,
        },
    ))
    .unwrap();

    let golden = json!({
        "format": 1,
        "canonical_ids": canonical_ids_json(),
        "fresh_store": fresh_json,
        "canonical_store": store_json,
        "canonical_session_view": view_json,
        "control_frames": {
            "client_hello": hello_json,
            "server_welcome": welcome_json,
            "server_response": response_json,
        },
    });
    assert_golden_json(&golden_dir().join("object_model_v1.json"), &golden);
}

#[test]
fn wire_help_all_shape_golden() {
    let help = build_help_all();
    let root = help
        .as_object()
        .expect("help.all result must be a JSON object");
    let methods = root
        .get("methods")
        .and_then(Value::as_object)
        .expect("help.all.methods must be an object");
    let block_types = root
        .get("block_types")
        .and_then(Value::as_object)
        .expect("help.all.block_types must be an object");

    let method_names: Vec<String> = methods.keys().cloned().collect();
    let method_entry_keys: BTreeMap<String, Vec<String>> = methods
        .iter()
        .map(|(name, entry)| (name.clone(), sorted_keys(entry)))
        .collect();
    let block_type_names: Vec<String> = block_types.keys().cloned().collect();
    let block_type_entry_keys: BTreeMap<String, Vec<String>> = block_types
        .iter()
        .map(|(name, entry)| (name.clone(), sorted_keys(entry)))
        .collect();
    let block_method_entry_keys: BTreeMap<String, BTreeMap<String, Vec<String>>> = block_types
        .iter()
        .map(|(creator, entry)| {
            let creator_methods = entry
                .get("methods")
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("block_type {creator} must have a methods object"));
            let keys_by_method: BTreeMap<String, Vec<String>> = creator_methods
                .iter()
                .map(|(name, method)| (name.clone(), sorted_keys(method)))
                .collect();
            (creator.clone(), keys_by_method)
        })
        .collect();

    let golden = json!({
        "format": 1,
        "root_keys": sorted_keys(&help),
        "method_names": method_names,
        "method_entry_keys": method_entry_keys,
        "block_type_names": block_type_names,
        "block_type_entry_keys": block_type_entry_keys,
        "block_method_entry_keys": block_method_entry_keys,
    });
    assert_golden_json(&golden_dir().join("help_all_shape.json"), &golden);
}
