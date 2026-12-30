//! Rex-aligned JSON Schema catalog for `help.all`, `session.help`, `block_creator.list`,
//! `session.describe_block`, `kore api list`, `kore api describe`, and `kore actions`.

use std::collections::BTreeMap;

use kore_proto::object_model::{
    ClientActionInfo, BlockActionSpec, BlockApi, BlockCreator, BlockMethodSpec, Flavor, HostId,
    MethodSpec, Surface, BROWSER_CREATOR, BROWSER_FLAVOR, FILE_CREATOR, FILE_FLAVOR, METHODS,
    TERMINAL_CREATOR, TERMINAL_EVENTS, TERMINAL_METHODS, TERMINAL_SHELL_FLAVOR,
};
use serde_json::{json, Value};

pub const FS_CREATOR: &str = "com.superlogical.fs";
pub const FS_FLAVOR: &str = "com.superlogical.fs.fs";
pub const TUNNEL_CREATOR: &str = "com.superlogical.tunnel";
pub const TUNNEL_DIAL_FLAVOR: &str = "com.superlogical.tunnel.dial";
pub const TUNNEL_LISTEN_FLAVOR: &str = "com.superlogical.tunnel.listen";

fn obj_schema(props: Value, required: &[&str]) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("type".into(), json!("object"));
    m.insert("properties".into(), props);
    if !required.is_empty() {
        m.insert("required".into(), json!(required));
    }
    m.insert("additionalProperties".into(), json!(false));
    Value::Object(m)
}

fn empty_obj_schema() -> Value {
    json!({ "type": "object", "additionalProperties": false })
}

fn rev_out_schema() -> Value {
    obj_schema(
        json!({ "revision": { "type": "integer", "minimum": 0, "description": "Session revision after the change." } }),
        &["revision"],
    )
}

fn control_method_meta(name: &str) -> (&'static str, Value, Value) {
    match name {
        "session.create" => (
            "Create a session, optionally with its first windows already in it.",
            obj_schema(
                json!({
                    "label": { "type": "string", "description": "Optional session label." },
                    "initial_windows": { "type": "array", "items": { "type": "object" }, "description": "Initial windows and layouts to create." },
                    "idempotency_key": { "type": "string", "description": "Optional idempotency key (600s TTL)." }
                }),
                &[],
            ),
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "initial_windows": { "type": "array", "items": { "type": "object" } }
                }),
                &["session_id"],
            ),
        ),
        "session.destroy" => (
            "Destroy a session and close every block in it.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "undoable": { "type": "boolean" }
                }),
                &["session_id"],
            ),
            empty_obj_schema(),
        ),
        "session.list" => (
            "List the sessions on the server.",
            empty_obj_schema(),
            obj_schema(
                json!({
                    "sessions": {
                        "type": "array",
                        "items": { "type": "object", "properties": { "session_id": { "type": "string" }, "label": { "type": "string" } } }
                    }
                }),
                &["sessions"],
            ),
        ),
        "session.move" => (
            "Move a session to another place in the order that session.list returns.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "position": { "type": "integer", "minimum": 0 }
                }),
                &["session_id", "position"],
            ),
            empty_obj_schema(),
        ),
        "session.set_label" => (
            "Set the session's label.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "label": { "type": "string" }
                }),
                &["session_id"],
            ),
            rev_out_schema(),
        ),
        "session.view" => (
            "Get the session's windows, their layouts, and their blocks in one snapshot.",
            obj_schema(json!({ "session_id": { "type": "string" } }), &["session_id"]),
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "label": { "type": "string" },
                    "revision": { "type": "integer" },
                    "active_window_id": { "type": ["string", "null"] },
                    "windows": { "type": "array", "items": { "type": "object" } },
                    "detached_block_ids": { "type": "array", "items": { "type": "string" } },
                    "blocks": { "type": "object" }
                }),
                &["session_id", "label", "revision", "windows", "blocks"],
            ),
        ),
        "session.list_blocks" => (
            "List every block in the session, including detached blocks.",
            obj_schema(json!({ "session_id": { "type": "string" } }), &["session_id"]),
            obj_schema(json!({ "blocks": { "type": "array", "items": { "type": "object" } } }), &["blocks"]),
        ),
        "session.list_clients" => (
            "List the clients attached to the session.",
            obj_schema(json!({ "session_id": { "type": "string" } }), &["session_id"]),
            obj_schema(json!({ "clients": { "type": "array", "items": { "type": "object" } } }), &["clients"]),
        ),
        "session.help" => (
            "Describe the methods this session accepts and the methods its blocks provide.",
            obj_schema(json!({ "session_id": { "type": "string" } }), &["session_id"]),
            obj_schema(
                json!({ "methods": { "type": "object" }, "block_types": { "type": "object" }, "http": { "type": "object" } }),
                &["methods", "block_types"],
            ),
        ),
        "session.attach" => (
            "Attach to a session: start receiving its events and get its current view.",
            obj_schema(json!({ "session_id": { "type": "string" } }), &["session_id"]),
            obj_schema(
                json!({ "client_id": { "type": "string" }, "view": { "type": "object" } }),
                &["client_id", "view"],
            ),
        ),
        "session.attach_all" => (
            "Start receiving events from the whole server and get the list of sessions.",
            obj_schema(
                json!({ "event_scope": { "type": "string", "enum": ["all", "attached_only", "layout_only"] } }),
                &[],
            ),
            obj_schema(json!({ "sessions": { "type": "array", "items": { "type": "object" } } }), &["sessions"]),
        ),
        "session.bootstrap" => (
            "Set up a new connection in one call: receive events, list sessions, attach, and mint data tickets.",
            obj_schema(
                json!({
                    "event_scope": { "type": "string" },
                    "attach_session_ids": { "type": ["array", "null"], "items": { "type": "string" } },
                    "preferred_session_id": { "type": "string" },
                    "data_tickets": { "type": "array", "items": { "type": "object" } }
                }),
                &["event_scope"],
            ),
            obj_schema(
                json!({
                    "client_id": { "type": "string" },
                    "server_status": { "type": "object" },
                    "attach_all": { "type": "object" },
                    "selected_session": { "type": ["object", "null"] },
                    "attached_sessions": { "type": ["array", "null"] },
                    "data_tickets": { "type": "array", "items": { "type": "object" } }
                }),
                &["client_id", "server_status", "attach_all"],
            ),
        ),
        "session.detach" => (
            "Detach the connection from a session while leaving the session running.",
            obj_schema(json!({ "session_id": { "type": "string" } }), &["session_id"]),
            empty_obj_schema(),
        ),
        "session.new_window" => (
            "Create a window (tab) and the polymorphic panels (blocks) in its layout.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "layout": { "type": "object", "description": "LayoutSpec tree of polymorphic blocks (terminal, file, browser, or custom)." },
                    "window_label": { "type": "string" },
                    "flavor": { "type": "string", "description": "Optional single-panel flavor shorthand when layout is omitted (terminal, file, browser, kore.panel.*)." },
                    "panel_config": { "type": ["object", "null"], "description": "Optional polymorphic panel config (e.g. {\"path\": \"/dir\"} or {\"url\": \"http://localhost:3000\"})." },
                    "label": { "type": "string", "description": "Optional block label when using flavor shorthand." },
                    "focus": { "type": "boolean" },
                    "idempotency_key": { "type": "string" }
                }),
                &["session_id"],
            ),
            obj_schema(
                json!({
                    "window_id": { "type": "string" },
                    "block_ids": { "type": "array", "items": { "type": "string" } },
                    "revision": { "type": "integer" }
                }),
                &["window_id", "block_ids", "revision"],
            ),
        ),
        "session.close_window" => (
            "Close a window and every block in it.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "undoable": { "type": "boolean" }
                }),
                &["session_id", "window_id"],
            ),
            rev_out_schema(),
        ),
        "session.focus_window" => (
            "Make a window the active window.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "window_id": { "type": "string" } }),
                &["session_id", "window_id"],
            ),
            rev_out_schema(),
        ),
        "session.focus_next_window" => (
            "Make the next window the active window.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "wrap": { "type": "boolean" } }),
                &["session_id"],
            ),
            rev_out_schema(),
        ),
        "session.focus_previous_window" => (
            "Make the previous window the active window.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "wrap": { "type": "boolean" } }),
                &["session_id"],
            ),
            rev_out_schema(),
        ),
        "session.move_window" => (
            "Move a window to another position in the session's window order.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "position": { "type": "integer", "minimum": 0 }
                }),
                &["session_id", "window_id", "position"],
            ),
            rev_out_schema(),
        ),
        "session.set_window_label" => (
            "Set a window's label.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "label": { "type": "string" }
                }),
                &["session_id", "window_id"],
            ),
            rev_out_schema(),
        ),
        "session.transfer_window" => (
            "Move a window, with its blocks still running, to another session.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "to_session_id": { "type": "string" },
                    "position": { "type": "integer" }
                }),
                &["session_id", "window_id", "to_session_id"],
            ),
            obj_schema(
                json!({
                    "source_revision": { "type": "integer" },
                    "target_revision": { "type": "integer" }
                }),
                &["source_revision", "target_revision"],
            ),
        ),
        "session.new_split" => (
            "Create polymorphic panels (blocks) in a new split beside an existing block or split.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "anchor_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "direction": { "type": "string", "enum": ["horizontal", "vertical"] },
                    "side": { "type": "string", "enum": ["before", "after"] },
                    "ratio": { "type": "number" },
                    "focus": { "type": "boolean" },
                    "layout": { "type": "object", "description": "LayoutSpec tree of polymorphic blocks (terminal, file, browser, or custom)." },
                    "flavor": { "type": "string", "description": "Optional single-panel flavor shorthand when layout is omitted (terminal, file, browser, kore.panel.*)." },
                    "panel_config": { "type": ["object", "null"], "description": "Optional polymorphic panel config (e.g. {\"path\": \"/dir\"} or {\"url\": \"http://localhost:3000\"})." },
                    "label": { "type": "string", "description": "Optional block label when using flavor shorthand." },
                    "idempotency_key": { "type": "string" }
                }),
                &["session_id", "direction", "side"],
            ),
            obj_schema(
                json!({
                    "anchor_id": { "type": "string" },
                    "split_ids": { "type": "array", "items": { "type": "string" } },
                    "block_ids": { "type": "array", "items": { "type": "string" } },
                    "revision": { "type": "integer" }
                }),
                &["anchor_id", "split_ids", "block_ids", "revision"],
            ),
        ),
        "session.new_block" => (
            "Create a detached polymorphic panel (block) without placing it in a window.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "flavor": { "type": "string", "description": "Panel flavor (terminal, file, browser, kore.terminal.shell, kore.panel.*). Defaults to kore.terminal.shell." },
                    "label": { "type": "string" },
                    "host": { "type": "string" },
                    "options": { "type": "object" },
                    "panel_config": { "type": ["object", "null"], "description": "Optional polymorphic panel config (e.g. {\"path\": \"/dir\"} or {\"url\": \"http://localhost:3000\"})." },
                    "idempotency_key": { "type": "string" }
                }),
                &["session_id"],
            ),
            obj_schema(
                json!({ "block_id": { "type": "string" }, "revision": { "type": "integer" } }),
                &["block_id", "revision"],
            ),
        ),
        "session.describe_block" => (
            "Get a block's details and the methods, events, and actions it provides.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "block_id": { "type": "string" } }),
                &["session_id", "block_id"],
            ),
            obj_schema(
                json!({ "block": { "type": "object" }, "api": { "type": "object" } }),
                &["block"],
            ),
        ),
        "session.detach_block" => (
            "Take a block out of its window without closing it.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "block_id": { "type": "string" } }),
                &["session_id", "block_id"],
            ),
            rev_out_schema(),
        ),
        "session.move_block" => (
            "Move a block, or place a detached one, in a new split beside another block.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "target": { "type": "string" },
                    "direction": { "type": "string", "enum": ["horizontal", "vertical"] },
                    "side": { "type": "string", "enum": ["before", "after"] },
                    "ratio": { "type": "number" },
                    "focus": { "type": "boolean" }
                }),
                &["session_id", "block_id", "target", "direction"],
            ),
            obj_schema(
                json!({ "split_id": { "type": "string" }, "revision": { "type": "integer" } }),
                &["split_id", "revision"],
            ),
        ),
        "session.swap_blocks" => (
            "Swap the places of two blocks.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_a": { "type": "string" },
                    "block_b": { "type": "string" }
                }),
                &["session_id", "block_a", "block_b"],
            ),
            rev_out_schema(),
        ),
        "session.resize_pane" => (
            "Move the border between two blocks to change their sizes.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "split_id": { "type": "string" },
                    "ratio": { "type": "number" }
                }),
                &["session_id", "split_id", "ratio"],
            ),
            rev_out_schema(),
        ),
        "session.zoom_block" => (
            "Zoom a block to fill its window, or undo the zoom.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "zoom": { "type": "boolean" }
                }),
                &["session_id"],
            ),
            obj_schema(
                json!({ "zoomed_block_id": { "type": ["string", "null"] }, "revision": { "type": "integer" } }),
                &["revision"],
            ),
        ),
        "session.set_block_label" => (
            "Set a block's label.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "label": { "type": "string" }
                }),
                &["session_id", "block_id"],
            ),
            rev_out_schema(),
        ),
        "session.set_block_config" => (
            "Update a polymorphic panel block's persisted panel_config (e.g. file path or browser URL) and broadcast block_config_changed + session_view_changed.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "panel_config": { "type": ["object", "null"], "description": "JSON object configuration (max 64 KiB), or null to clear." },
                    "merge": { "type": "boolean", "description": "When true, shallow-merge keys into existing panel_config (null values delete keys) instead of replacing." }
                }),
                &["session_id", "block_id"],
            ),
            rev_out_schema(),
        ),
        "session.own_block" => (
            "Claim blocks for the calling client.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_ids": { "type": "array", "items": { "type": "string" } },
                    "mode": { "type": "string", "enum": ["take", "request"] }
                }),
                &["session_id"],
            ),
            obj_schema(
                json!({ "blocks": { "type": "array", "items": { "type": "object" } } }),
                &["blocks"],
            ),
        ),
        "session.disown_block" => (
            "Give up the calling client's claim on blocks.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_ids": { "type": "array", "items": { "type": "string" } }
                }),
                &["session_id"],
            ),
            obj_schema(
                json!({ "blocks": { "type": "array", "items": { "type": "object" } } }),
                &["blocks"],
            ),
        ),
        "session.focus_block" => (
            "Focus a block and make its window the active window.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "block_id": { "type": "string" } }),
                &["session_id", "block_id"],
            ),
            rev_out_schema(),
        ),
        "session.focus_direction" => (
            "Move focus to the nearest block to the left, right, above, or below.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "direction": { "type": "string", "enum": ["left", "right", "up", "down"] }
                }),
                &["session_id", "direction"],
            ),
            rev_out_schema(),
        ),
        "session.focus_next_pane" => (
            "Move focus to the next block in the active window.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "wrap": { "type": "boolean" } }),
                &["session_id"],
            ),
            rev_out_schema(),
        ),
        "session.focus_previous_pane" => (
            "Move focus to the previous block in the active window.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "wrap": { "type": "boolean" } }),
                &["session_id"],
            ),
            rev_out_schema(),
        ),
        "focus_history.reverse" => (
            "Step back through the focus changes the calling principal made.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "cursor": { "type": "integer" }
                }),
                &[],
            ),
            obj_schema(
                json!({
                    "reversed": { "type": "boolean" },
                    "session_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "cursor": { "type": "integer" }
                }),
                &["reversed"],
            ),
        ),
        "session.new_layer" => (
            "Create polymorphic panels (blocks) in a new floating layer at the front of a window.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "layout": { "type": "object" },
                    "flavor": { "type": "string", "description": "Optional single-panel flavor shorthand when layout is omitted (terminal, file, browser, kore.panel.*)." },
                    "panel_config": { "type": ["object", "null"], "description": "Optional polymorphic panel config." },
                    "label": { "type": "string" },
                    "bounds": { "type": "object" },
                    "focus": { "type": "boolean" },
                    "idempotency_key": { "type": "string" }
                }),
                &["session_id", "bounds"],
            ),
            obj_schema(
                json!({
                    "layer_id": { "type": "string" },
                    "block_ids": { "type": "array", "items": { "type": "string" } },
                    "revision": { "type": "integer" }
                }),
                &["layer_id", "block_ids", "revision"],
            ),
        ),
        "session.float_block" => (
            "Move a block out of its window's layout into a new floating layer.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "bounds": { "type": "object" }
                }),
                &["session_id", "block_id"],
            ),
            obj_schema(
                json!({ "layer_id": { "type": "string" }, "revision": { "type": "integer" } }),
                &["layer_id", "revision"],
            ),
        ),
        "session.close_layer" => (
            "Close a floating layer and every block in it.",
            obj_schema(
                json!({ "session_id": { "type": "string" }, "layer_id": { "type": "string" } }),
                &["session_id", "layer_id"],
            ),
            rev_out_schema(),
        ),
        "session.raise_layer" => (
            "Move a floating layer to the front, or just above another floating layer.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "layer_id": { "type": "string" },
                    "relative_to": { "type": "string" }
                }),
                &["session_id", "layer_id"],
            ),
            rev_out_schema(),
        ),
        "session.lower_layer" => (
            "Move a floating layer to the back, or just below another floating layer.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "layer_id": { "type": "string" },
                    "relative_to": { "type": "string" }
                }),
                &["session_id", "layer_id"],
            ),
            rev_out_schema(),
        ),
        "session.resize_layer" => (
            "Move or resize a floating layer.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "layer_id": { "type": "string" },
                    "bounds": { "type": "object" }
                }),
                &["session_id", "layer_id", "bounds"],
            ),
            rev_out_schema(),
        ),
        "session.set_layer_state" => (
            "Minimize a floating layer or return it to normal.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "layer_id": { "type": "string" },
                    "state": { "type": "string", "enum": ["normal", "minimized"] },
                    "raise": { "type": "boolean" },
                    "focus": { "type": "boolean" }
                }),
                &["session_id", "layer_id", "state"],
            ),
            rev_out_schema(),
        ),
        "block.close" => (
            "Close a block and end the program running in it.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "keep_last": { "type": "boolean" },
                    "undoable": { "type": "boolean" }
                }),
                &["session_id"],
            ),
            obj_schema(
                json!({ "block_id": { "type": "string" }, "revision": { "type": "integer" } }),
                &["block_id", "revision"],
            ),
        ),
        "block.event" => (
            "Send an input event, such as a key press, paste, mouse, wheel, or focus event, to a block.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "event": {
                        "type": "object",
                        "properties": {
                            "type": { "type": "string", "enum": ["key", "paste", "mouse", "wheel", "focus"] },
                            "payload": { "type": "object" }
                        },
                        "required": ["type"]
                    },
                    "client_seq": { "type": "integer", "minimum": 0 }
                }),
                &["session_id", "block_id", "event"],
            ),
            empty_obj_schema(),
        ),
        "block.method" => (
            "Call a method that a block provides and return its result.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "method": { "type": "string" },
                    "args": { "type": "object" },
                    "client_seq": { "type": "integer", "minimum": 0 }
                }),
                &["session_id", "block_id", "method"],
            ),
            json!({ "description": "The block method's own result." }),
        ),
        "block.wait" => (
            "Wait until a block reaches a semantic prompt, command, or exit transition, without polling.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "until": { "type": "string", "enum": ["prompt", "command_finished", "exit"] },
                    "timeout_ms": { "type": "integer", "minimum": 1, "maximum": 300000, "description": "Maximum wait in milliseconds (default 30000)." }
                }),
                &["session_id", "block_id", "until"],
            ),
            obj_schema(
                json!({
                    "ok": { "type": "boolean" },
                    "event": { "type": "string", "enum": ["prompt_ready", "command_finished", "exited"] },
                    "block_id": { "type": "string" },
                    "waited_ms": { "type": "integer", "minimum": 0 },
                    "command": { "type": "string" },
                    "exit_code": { "type": ["integer", "null"] },
                    "index": { "type": "integer", "minimum": 0 },
                    "duration_ms": { "type": "integer", "minimum": 0 },
                    "untrusted": { "type": "boolean" },
                    "trust": { "type": "string" }
                }),
                &["ok", "event", "block_id", "waited_ms", "untrusted", "trust"],
            ),
        ),
        "block_creator.list" => (
            "List the creators the server can make blocks with, and their flavors.",
            empty_obj_schema(),
            obj_schema(json!({ "creators": { "type": "array", "items": { "type": "object" } } }), &["creators"]),
        ),
        "data.connect" => (
            "Get a one-time ticket for opening a data connection to a block over /ws/data.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "data_ref_id": { "type": "string" },
                    "subprotocol": { "type": "string" }
                }),
                &["session_id", "block_id", "data_ref_id"],
            ),
            obj_schema(
                json!({
                    "ticket": { "type": "string" },
                    "expires_in_ms": { "type": "integer", "minimum": 0 }
                }),
                &["ticket", "expires_in_ms"],
            ),
        ),
        "client.list" => (
            "List the clients connected to the server, in the order they connected.",
            obj_schema(
                json!({
                    "kinds": { "type": "array", "items": { "type": "string" } },
                    "session_id": { "type": "string" }
                }),
                &[],
            ),
            obj_schema(json!({ "clients": { "type": "array", "items": { "type": "object" } } }), &["clients"]),
        ),
        "client.inspect" => (
            "Get one connected client's details, including the actions it offers.",
            obj_schema(json!({ "client_id": { "type": "string" } }), &["client_id"]),
            obj_schema(
                json!({
                    "client": { "type": "object" },
                    "actions": { "type": "array", "items": { "type": "object" } }
                }),
                &["client"],
            ),
        ),
        "client.set_label" => (
            "Set or remove this client's label.",
            obj_schema(json!({ "label": { "type": "string" } }), &["label"]),
            empty_obj_schema(),
        ),
        "client.undo_close" => (
            "Reopen what this client closed most recently (a pane, window, or session).",
            empty_obj_schema(),
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "window_id": { "type": "string" },
                    "block_id": { "type": "string" }
                }),
                &[],
            ),
        ),
        "client.perform" => (
            "Ask another connected client to perform one of its actions and wait for its answer.",
            obj_schema(
                json!({
                    "client_id": { "type": "string" },
                    "action": { "type": "string" },
                    "args": { "type": "object" },
                    "origin": { "type": "string" },
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" },
                    "timeout_ms": { "type": "integer" }
                }),
                &["client_id", "action"],
            ),
            obj_schema(
                json!({ "performed_by": { "type": "string" }, "result": {} }),
                &["performed_by"],
            ),
        ),
        "client.reply" => (
            "Answer a client_call_requested, client_perform_requested, or client_prompt_requested event.",
            obj_schema(
                json!({
                    "call_id": { "type": "string" },
                    "result": {},
                    "error": { "type": "object", "properties": { "code": { "type": "string" }, "message": { "type": "string" } } }
                }),
                &["call_id"],
            ),
            empty_obj_schema(),
        ),
        "client.keymap" => (
            "Get what each key does for this client, combining client defaults, kore.toml, scripts, and overrides.",
            obj_schema(
                json!({
                    "actions": { "type": ["array", "null"], "items": { "type": "object" } },
                    "server_actions": { "type": "string", "enum": ["all", "configured", "none"] },
                    "defaults": { "type": ["array", "null"], "items": { "type": "object" } },
                    "overrides": { "type": ["array", "null"], "items": { "type": "object" } }
                }),
                &[],
            ),
            obj_schema(
                json!({
                    "bindings": { "type": "array", "items": { "type": "object" } },
                    "diagnostics": { "type": "array", "items": { "type": "object" } },
                    "actions": { "type": "array", "items": { "type": "object" } },
                    "modes": { "type": "array", "items": { "type": "object" } }
                }),
                &["bindings", "diagnostics"],
            ),
        ),
        "client.action" => (
            "Perform an action from the configuration file or a block, as this client.",
            obj_schema(
                json!({
                    "action": { "type": "string" },
                    "args": { "type": "object" },
                    "origin": { "type": "string" },
                    "session_id": { "type": "string" },
                    "block_id": { "type": "string" }
                }),
                &["action"],
            ),
            obj_schema(
                json!({
                    "result": {},
                    "client_actions": { "type": "array", "items": { "type": "object" } }
                }),
                &["client_actions"],
            ),
        ),
        "client.key" => (
            "Send a key to a block, giving key bindings the first chance at it.",
            obj_schema(
                json!({
                    "session_id": { "type": "string" },
                    "key": { "type": "object" },
                    "block_id": { "type": "string" },
                    "prefix": { "type": ["array", "null"], "items": { "type": "string" } }
                }),
                &["session_id", "key"],
            ),
            obj_schema(json!({ "handled": { "type": "boolean" } }), &["handled"]),
        ),
        "client.set_script" => (
            "Load scripts for this client, replacing any it loaded before.",
            obj_schema(
                json!({ "scripts": { "type": ["array", "null"], "items": { "type": "object" } } }),
                &["scripts"],
            ),
            obj_schema(
                json!({
                    "bindings": { "type": "array", "items": { "type": "object" } },
                    "all_keys": { "type": "boolean" },
                    "diagnostics": { "type": "array", "items": { "type": "object" } }
                }),
                &[],
            ),
        ),
        "target.resolve" => (
            "Look up sessions, windows, blocks, or clients by ID, label, or position.",
            obj_schema(
                json!({
                    "queries": { "type": "array", "items": { "type": "object" } }
                }),
                &["queries"],
            ),
            obj_schema(json!({ "results": { "type": "array", "items": { "type": "object" } } }), &["results"]),
        ),
        "target.complete" => (
            "List labels, window positions, and short IDs starting with a prefix.",
            obj_schema(
                json!({
                    "kind": { "type": "string" },
                    "prefix": { "type": "string" },
                    "session_id": { "type": "string" }
                }),
                &["kind"],
            ),
            obj_schema(
                json!({ "completions": { "type": "array", "items": { "type": "object" } } }),
                &["completions"],
            ),
        ),
        "server.status" => (
            "Get the server's identity, session count, configuration, listeners, and pairing status.",
            empty_obj_schema(),
            obj_schema(
                json!({
                    "pid": { "type": "integer" },
                    "instance_id": { "type": "string" },
                    "host_id": { "type": "string" },
                    "started_at": { "type": "string" },
                    "exit_empty": { "type": "boolean" },
                    "session_count": { "type": "integer" },
                    "config": { "type": "object" },
                    "api_revision": { "type": "integer" },
                    "api_min_revision": { "type": "integer" },
                    "listeners": { "type": "array", "items": { "type": "object" } },
                    "pairing": { "type": "object" }
                }),
                &["pid", "instance_id", "started_at", "exit_empty", "session_count", "config"],
            ),
        ),
        "server.version" => (
            "Get the version of Kore that the server is running and how it was built.",
            empty_obj_schema(),
            obj_schema(
                json!({
                    "rex_version": { "type": "string" },
                    "platform": { "type": "string" },
                    "dirty": { "type": "boolean" },
                    "commit": { "type": "string" },
                    "built_at": { "type": "string" },
                    "api_revision": { "type": "integer" },
                    "api_min_revision": { "type": "integer" }
                }),
                &["rex_version", "platform", "dirty"],
            ),
        ),
        "server.whoami" => (
            "Get how the server identified the calling principal.",
            empty_obj_schema(),
            obj_schema(
                json!({ "principal": { "type": "object" }, "account": { "type": "object" } }),
                &["principal"],
            ),
        ),
        "server.config_reload" => (
            "Reload kore.toml and hosts.json and tell every client to fetch its keymap again.",
            empty_obj_schema(),
            obj_schema(
                json!({
                    "generation": { "type": "integer" },
                    "diagnostics": { "type": "array", "items": { "type": "object" } }
                }),
                &["generation", "diagnostics"],
            ),
        ),
        "server.stop" => (
            "Shut the server down, or with if_idle, only if nothing is using it.",
            obj_schema(json!({ "if_idle": { "type": "boolean" } }), &[]),
            empty_obj_schema(),
        ),
        "server.pairing.open" => (
            "Open a device pairing window and return the pairing link to show as a QR code.",
            obj_schema(json!({ "name": { "type": "string", "description": "Optional server display name." } }), &[]),
            obj_schema(
                json!({ "pairing": { "type": "object" }, "link": { "type": "string" } }),
                &["pairing", "link"],
            ),
        ),
        "server.pairing.confirm" => (
            "Confirm a pending device pairing request once the verification code matches.",
            obj_schema(json!({ "device_id": { "type": "string" } }), &["device_id"]),
            obj_schema(json!({ "pairing": { "type": "object" } }), &["pairing"]),
        ),
        "server.pairing.reject" => (
            "Reject a pending device pairing request while keeping the window open.",
            obj_schema(json!({ "device_id": { "type": "string" } }), &["device_id"]),
            obj_schema(json!({ "pairing": { "type": "object" } }), &["pairing"]),
        ),
        "server.pairing.close" => (
            "Close the active pairing window so no new devices can ask to pair.",
            empty_obj_schema(),
            obj_schema(json!({ "pairing": { "type": "object" } }), &["pairing"]),
        ),
        "server.pairing.remove" => (
            "Unpair a previously paired device so it can no longer reach the server.",
            obj_schema(json!({ "device_id": { "type": "string" } }), &["device_id"]),
            obj_schema(json!({ "pairing": { "type": "object" } }), &["pairing"]),
        ),
        "hosts.list" => (
            "List the server's configured remote hosts.",
            empty_obj_schema(),
            obj_schema(
                json!({
                    "hosts": { "type": "array", "items": { "type": "object" } },
                    "hash": { "type": "string" },
                    "diagnostics": { "type": "array", "items": { "type": "object" } }
                }),
                &["hosts", "hash"],
            ),
        ),
        "hosts.put" => (
            "Add a host to the server's host list, or replace the host with the same ID.",
            obj_schema(json!({ "host": { "type": "object" } }), &["host"]),
            obj_schema(
                json!({ "host": { "type": "object" }, "hash": { "type": "string" } }),
                &["host", "hash"],
            ),
        ),
        "hosts.remove" => (
            "Remove a host from the server's host list.",
            obj_schema(json!({ "id": { "type": "string" } }), &[]),
            obj_schema(
                json!({ "removed": { "type": "boolean" }, "hash": { "type": "string" } }),
                &["removed", "hash"],
            ),
        ),
        "batch.apply" => (
            "Apply several synchronous control method calls in order.",
            obj_schema(
                json!({
                    "ops": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 64,
                        "description": "Operations to apply in order.",
                        "items": obj_schema(
                            json!({
                                "method": { "type": "string", "description": "Synchronous control method name." },
                                "args": { "type": ["object", "null"], "description": "Arguments for the method." }
                            }),
                            &["method"],
                        )
                    },
                    "on_error": {
                        "type": "string",
                        "enum": ["abort", "continue"],
                        "description": "Stop at the first failing operation (default) or run all of them."
                    },
                    "idempotency_key": { "type": "string", "description": "Optional idempotency key (600s TTL)." }
                }),
                &["ops"],
            ),
            obj_schema(
                json!({
                    "ok": { "type": "boolean", "description": "True when every operation succeeded." },
                    "results": {
                        "type": "array",
                        "items": { "type": "object" },
                        "description": "Per-operation results in the order they ran."
                    },
                    "applied": { "type": "integer", "minimum": 0 },
                    "failed": { "type": "integer", "minimum": 0 }
                }),
                &["ok", "results", "applied"],
            ),
        ),
        "help.all" => (
            "Describe every method the server provides, including block methods and schemas.",
            empty_obj_schema(),
            obj_schema(
                json!({ "methods": { "type": "object" }, "block_types": { "type": "object" } }),
                &["methods", "block_types"],
            ),
        ),
        _ => ("Control plane RPC method.", json!({ "type": "object" }), json!({ "type": "object" })),
    }
}

fn terminal_method_spec(name: &str) -> BlockMethodSpec {
    let act = |aname: &str, title: &str, desc: &str, cat: &str, kw: &str| BlockActionSpec {
        name: aname.to_string(),
        title: title.to_string(),
        args: None,
        category: Some(cat.to_string()),
        description: Some(desc.to_string()),
        keywords: (!kw.is_empty()).then(|| kw.to_string()),
        repeats: None,
    };

    match name {
        "blob_read" => BlockMethodSpec {
            description: Some("Read the next chunk of a paginated format or ports blob.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "id": { "type": "integer", "minimum": 1 },
                    "offset": { "type": "integer", "minimum": 0 },
                    "max_bytes": { "type": "integer", "minimum": 0 }
                }),
                &["id", "offset"],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "content": { "type": "string" },
                    "eof": { "type": "boolean" },
                    "id": { "type": "integer" },
                    "total": { "type": "integer" }
                }),
                &["content"],
            )),
            actions: Vec::new(),
        },
        "clear" => BlockMethodSpec {
            description: Some("Clear the terminal screen and scrollback buffer without resetting modes.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(empty_obj_schema()),
            actions: vec![act("clear", "Clear Scrollback", "Clear the terminal screen and scrollback buffer.", "Terminal", "clear scrollback cls")],
        },
        "clipboard_read" => BlockMethodSpec {
            description: Some("Read text copied to the clipboard via OSC 52 by a program in the terminal.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "id": { "type": "integer", "minimum": 0 },
                    "offset": { "type": "integer", "minimum": 0 },
                    "max_bytes": { "type": "integer", "minimum": 0 }
                }),
                &[],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "id": { "type": "integer" },
                    "data": { "type": "string" },
                    "total": { "type": "integer" },
                    "eof": { "type": "boolean" }
                }),
                &["id", "data", "total", "eof"],
            )),
            actions: Vec::new(),
        },
        "download_begin" => BlockMethodSpec {
            description: Some("Open a file relative to the terminal cwd for download and return a /ws/data ticket.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "ref": { "type": "string" },
                    "path": { "type": "string" },
                    "if_none_match": { "type": "string" }
                }),
                &["ref", "path"],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "ticket": { "type": "string" },
                    "expires_in_ms": { "type": "integer" },
                    "not_modified": { "type": "boolean" },
                    "path": { "type": "string" },
                    "name": { "type": "string" },
                    "size": { "type": "integer" },
                    "modified_at": { "type": "string" },
                    "version": { "type": "string" }
                }),
                &["path", "name", "size", "modified_at"],
            )),
            actions: Vec::new(),
        },
        "format" => BlockMethodSpec {
            description: Some("Format the terminal screen and scrollback as plain text, VT escape sequences, or HTML.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "format": { "type": "string", "enum": ["text", "vt", "html"] },
                    "trim": { "type": "boolean" },
                    "unwrap": { "type": "boolean" },
                    "max_bytes": { "type": "integer", "minimum": 0 }
                }),
                &[],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "content": { "type": "string" },
                    "eof": { "type": "boolean" },
                    "id": { "type": "integer" },
                    "total": { "type": "integer" }
                }),
                &["content"],
            )),
            actions: Vec::new(),
        },
        "command_history" => BlockMethodSpec {
            description: Some("Return the OSC 133 semantic prompt command history for this terminal block.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "last_command": { "type": ["string", "null"] },
                    "last_exit_code": { "type": ["integer", "null"] },
                    "last_prompt_at": { "type": ["integer", "null"] },
                    "running_command": { "type": ["string", "null"] },
                    "history": { "type": "array", "items": { "type": "object" } }
                }),
                &[],
            )),
            actions: Vec::new(),
        },
        "input_mode" => BlockMethodSpec {
            description: Some("Get how the terminal handles typed input (echo, canonical line mode, and signals).".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "echo": { "type": "boolean" },
                    "canonical": { "type": "boolean" },
                    "signals": { "type": "boolean" }
                }),
                &["echo", "canonical", "signals"],
            )),
            actions: Vec::new(),
        },
        "list_dir" => BlockMethodSpec {
            description: Some("List directory entries relative to the terminal's current working directory.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "path": { "type": "string" },
                    "prefix": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1 },
                    "files": { "type": "boolean" }
                }),
                &[],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "path": { "type": "string" },
                    "home": { "type": "string" },
                    "status": { "type": "string" },
                    "entries": { "type": "array", "items": { "type": "object" } },
                    "truncated": { "type": "boolean" }
                }),
                &["path", "home", "status", "entries", "truncated"],
            )),
            actions: Vec::new(),
        },
        "modes" => BlockMethodSpec {
            description: Some("List active terminal modes (alternate screen, bracketed paste, mouse reporting, etc.).".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "screen": { "type": "string", "enum": ["primary", "alternate"] },
                    "modes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "number": { "type": "integer" },
                                "ansi": { "type": "boolean" },
                                "set": { "type": "boolean" },
                                "enabled": { "type": "boolean" },
                                "default": { "type": "boolean" }
                            },
                            "required": ["name", "number", "set"]
                        }
                    }
                }),
                &["screen", "modes"],
            )),
            actions: Vec::new(),
        },
        "ports" => BlockMethodSpec {
            description: Some("List TCP ports that processes inside the terminal's process tree are listening on.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "status": { "type": "string" },
                    "ports": { "type": "array", "items": { "type": "object" } },
                    "processes": { "type": "array", "items": { "type": "object" } }
                }),
                &["status", "ports", "processes"],
            )),
            actions: Vec::new(),
        },
        "process" => BlockMethodSpec {
            description: Some("Inspect the terminal's foreground process, child process, ancestors, and last exit.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "foreground": { "type": ["object", "null"] },
                    "child": { "type": ["object", "null"] },
                    "ancestors": { "type": "array", "items": { "type": "object" } },
                    "home": { "type": "string" },
                    "last_exit": { "type": ["object", "null"] }
                }),
                &[],
            )),
            actions: Vec::new(),
        },
        "program_resume_records" => BlockMethodSpec {
            description: Some("List OSC 7577 program resume records reported by programs in this terminal.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({ "records": { "type": "array", "items": { "type": "object" } } }),
                &["records"],
            )),
            actions: Vec::new(),
        },
        "program_status" => BlockMethodSpec {
            description: Some("Get OSC 7501 structured program status records and aggregate activity.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "records": { "type": "array", "items": { "type": "object" } },
                    "activity": { "type": "string" },
                    "focused_record_id": { "type": ["string", "null"] }
                }),
                &["records"],
            )),
            actions: Vec::new(),
        },
        "pwd" => BlockMethodSpec {
            description: Some("Get the terminal's current working directory.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({ "pwd": { "type": ["string", "null"] }, "owner": { "type": ["object", "null"] } }),
                &[],
            )),
            actions: Vec::new(),
        },
        "reset" => BlockMethodSpec {
            description: Some("Reset the terminal to its initial state and clear screen and scrollback.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(empty_obj_schema()),
            actions: vec![act("reset", "Reset Terminal", "Reset terminal state and clear screen and scrollback.", "Pane", "reset terminal hard")],
        },
        "resize" => BlockMethodSpec {
            description: Some("Request a terminal size in columns and rows (applies immediately if caller owns or block is unowned).".into()),
            input_schema: Some(obj_schema(
                json!({
                    "columns": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "rows": { "type": "integer", "minimum": 1, "maximum": 65535 },
                    "cell_width_px": { "type": ["integer", "null"] },
                    "cell_height_px": { "type": ["integer", "null"] }
                }),
                &["columns", "rows"],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "columns": { "type": "integer" },
                    "rows": { "type": "integer" },
                    "cell_width_px": { "type": "integer" },
                    "cell_height_px": { "type": "integer" },
                    "owner": { "type": ["string", "null"] },
                    "desired": { "type": "array", "items": { "type": "object" } }
                }),
                &["columns", "rows", "cell_width_px", "cell_height_px", "owner", "desired"],
            )),
            actions: Vec::new(),
        },
        "set_theme" => BlockMethodSpec {
            description: Some("Update default foreground, background, cursor, and palette colors for the terminal.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "foreground": { "type": "string" },
                    "background": { "type": "string" },
                    "cursor": { "type": "string" },
                    "palette": { "type": ["array", "null"], "items": { "type": "string" } },
                    "scheme": { "type": "string", "enum": ["dark", "light"] }
                }),
                &[],
            )),
            output_schema: Some(empty_obj_schema()),
            actions: Vec::new(),
        },
        "size" => BlockMethodSpec {
            description: Some("Get the terminal's current size, owner, and per-client desired sizes.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "columns": { "type": "integer" },
                    "rows": { "type": "integer" },
                    "cell_width_px": { "type": "integer" },
                    "cell_height_px": { "type": "integer" },
                    "owner": { "type": ["string", "null"] },
                    "desired": { "type": "array", "items": { "type": "object" } }
                }),
                &["columns", "rows", "cell_width_px", "cell_height_px", "owner", "desired"],
            )),
            actions: Vec::new(),
        },
        "title" => BlockMethodSpec {
            description: Some("Get the terminal's title and the process that set it.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({ "title": { "type": "string" }, "owner": { "type": ["object", "null"] } }),
                &["title"],
            )),
            actions: Vec::new(),
        },
        "upload_begin" => BlockMethodSpec {
            description: Some("Reserve a file upload destination in the terminal's cwd and return a /ws/data ticket.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "ref": { "type": "string" },
                    "name": { "type": "string" },
                    "size": { "type": "integer", "minimum": 0 },
                    "batch": { "type": "string" },
                    "index": { "type": "integer", "minimum": 0 },
                    "count": { "type": "integer", "minimum": 1 }
                }),
                &["ref", "name", "size"],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "ticket": { "type": "string" },
                    "expires_in_ms": { "type": "integer" }
                }),
                &["ticket", "expires_in_ms"],
            )),
            actions: Vec::new(),
        },
        "write" => BlockMethodSpec {
            description: Some("Write raw text or bytes directly to the terminal's PTY input.".into()),
            input_schema: Some(obj_schema(
                json!({ "data": { "type": "string", "description": "UTF-8 input bytes to write." } }),
                &["data"],
            )),
            output_schema: Some(obj_schema(
                json!({ "bytes_written": { "type": "integer", "minimum": 0 } }),
                &["bytes_written"],
            )),
            actions: vec![act("write", "Write Text", "Write raw bytes to the focused terminal.", "Terminal", "write input send")],
        },
        "wake" => BlockMethodSpec {
            description: Some("Wake a dormant or exited terminal block, re-spawning its shell or trusted resume record.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(json!({ "woken": { "type": "boolean" } }), &["woken"])),
            actions: vec![act("wake", "Wake Terminal", "Restart a dormant or exited terminal pane.", "Pane", "wake resume restart")],
        },
        "set_ephemeral" => BlockMethodSpec {
            description: Some("Toggle whether a terminal block is ephemeral (skipped on checkpoint persistence).".into()),
            input_schema: Some(obj_schema(json!({ "ephemeral": { "type": "boolean" } }), &["ephemeral"])),
            output_schema: Some(empty_obj_schema()),
            actions: Vec::new(),
        },
        "capture" => BlockMethodSpec {
            description: Some("Capture recent terminal lines or screen content as plain text, ANSI, or HTML.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "lines": { "type": "integer", "minimum": 1 },
                    "ansi": { "type": "boolean" },
                    "screen": { "type": "boolean" },
                    "format": { "type": "string", "enum": ["text", "vt", "html"] },
                    "trim": { "type": "boolean" },
                    "unwrap": { "type": "boolean" },
                    "max_bytes": { "type": "integer", "minimum": 0 }
                }),
                &[],
            )),
            output_schema: Some(obj_schema(
                json!({ "content": { "type": "string" } }),
                &["content"],
            )),
            actions: Vec::new(),
        },
        "send_key" => BlockMethodSpec {
            description: Some("Send one or more named keys (e.g. Enter, C-c, Up, M-x) to the terminal.".into()),
            input_schema: Some(obj_schema(
                json!({
                    "key": { "type": "string" },
                    "keys": { "type": "array", "items": { "type": "string" } }
                }),
                &[],
            )),
            output_schema: Some(obj_schema(
                json!({ "bytes_written": { "type": "integer", "minimum": 0 } }),
                &["bytes_written"],
            )),
            actions: vec![act("send_key", "Send Key", "Send named keys to the focused terminal.", "Terminal", "key send")],
        },
        "rename" => BlockMethodSpec {
            description: Some("Rename the terminal block's label and title.".into()),
            input_schema: Some(obj_schema(json!({ "label": { "type": "string" } }), &["label"])),
            output_schema: Some(obj_schema(
                json!({
                    "block_id": { "type": "string" },
                    "label": { "type": "string" },
                    "revision": { "type": "integer" }
                }),
                &["block_id", "label", "revision"],
            )),
            actions: vec![act("rename", "Rename Terminal", "Set a custom label on the terminal pane.", "Pane", "rename label title")],
        },
        _ => BlockMethodSpec::default(),
    }
}

fn terminal_event_schema(name: &str) -> Value {
    match name {
        "bell" => empty_obj_schema(),
        "child_exited" => obj_schema(
            json!({ "exit_code": { "type": "integer" }, "error": { "type": ["string", "null"] } }),
            &["exit_code"],
        ),
        "clipboard_written" => obj_schema(
            json!({
                "id": { "type": "integer" },
                "selection": { "type": "string" },
                "data": { "type": "string" },
                "total": { "type": "integer" }
            }),
            &["id", "total"],
        ),
        "desktop_notification" => obj_schema(
            json!({ "title": { "type": "string" }, "body": { "type": "string" } }),
            &["title", "body"],
        ),
        "ports_changed" => obj_schema(
            json!({
                "status": { "type": "string" },
                "ports": { "type": "array", "items": { "type": "object" } },
                "processes": { "type": "array", "items": { "type": "object" } }
            }),
            &["status", "ports"],
        ),
        "process_changed" => obj_schema(
            json!({
                "foreground": { "type": ["object", "null"] },
                "child": { "type": ["object", "null"] }
            }),
            &[],
        ),
        "program_resume_changed" => obj_schema(
            json!({ "records": { "type": "array", "items": { "type": "object" } }, "reason": { "type": "string" } }),
            &["records", "reason"],
        ),
        "program_status_changed" => obj_schema(
            json!({ "id": { "type": "string" }, "record": { "type": "object" }, "reason": { "type": "string" } }),
            &["id", "record", "reason"],
        ),
        "program_status_removed" => obj_schema(
            json!({ "ids": { "type": "array", "items": { "type": "string" } }, "reason": { "type": "string" } }),
            &["ids", "reason"],
        ),
        "progress_report" => obj_schema(
            json!({ "state": { "type": "string" }, "progress": { "type": ["integer", "null"] } }),
            &["state"],
        ),
        "pwd_changed" => obj_schema(
            json!({ "pwd": { "type": "string" }, "owner": { "type": ["object", "null"] } }),
            &["pwd"],
        ),
        "semantic_prompt" => obj_schema(
            json!({ "kind": { "type": "string" }, "exit_code": { "type": ["integer", "null"] } }),
            &["kind"],
        ),
        "size_changed" => obj_schema(
            json!({
                "columns": { "type": "integer" },
                "rows": { "type": "integer" },
                "cell_width_px": { "type": "integer" },
                "cell_height_px": { "type": "integer" }
            }),
            &["columns", "rows"],
        ),
        "title_changed" => obj_schema(
            json!({ "title": { "type": "string" }, "owner": { "type": ["object", "null"] } }),
            &["title"],
        ),
        _ => json!({ "type": "object" }),
    }
}

pub fn terminal_block_api() -> BlockApi {
    let mut methods = BTreeMap::new();
    for &m in TERMINAL_METHODS {
        methods.insert(m.to_string(), terminal_method_spec(m));
    }
    let mut events = BTreeMap::new();
    for e in TERMINAL_EVENTS {
        if e.supported {
            events.insert(e.name.to_string(), terminal_event_schema(e.name));
        }
    }
    BlockApi { methods, events }
}

pub fn kore_terminal_creator(host_id: HostId) -> BlockCreator {
    BlockCreator {
        name: TERMINAL_CREATOR.to_string(),
        title: "Terminal".to_string(),
        description: "Interactive PTY terminal powered by libghostty-vt".to_string(),
        flavors: vec![Flavor {
            name: "shell".to_string(),
            flavor: TERMINAL_SHELL_FLAVOR.to_string(),
            title: "Shell".to_string(),
            description: "Interactive login shell or command PTY".to_string(),
            options_schema: Some(json!({
                "type": "object",
                "properties": {
                    "cwd": { "type": "string" },
                    "command": { "type": "array", "items": { "type": "string" } },
                    "env": { "type": "object", "additionalProperties": { "type": "string" } },
                    "exit": { "type": "string", "enum": ["close", "keep_open"] },
                    "ephemeral": { "type": "boolean" },
                    "agent": { "type": "string" }
                }
            })),
        }],
        api: terminal_block_api(),
        host_id,
        features: vec![
            "pty".into(),
            "scrollback".into(),
            "osc52".into(),
            "osc133".into(),
            "osc7501".into(),
            "osc7577".into(),
        ],
    }
}

pub fn fs_block_creator(host_id: HostId) -> BlockCreator {
    let mut methods = BTreeMap::new();
    methods.insert(
        "download_begin".into(),
        BlockMethodSpec {
            description: Some(
                "Prepare files and directories to download over a rex.data.bytes.v1 data stream."
                    .into(),
            ),
            input_schema: Some(obj_schema(
                json!({
                    "ref": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" } }
                }),
                &["ref", "paths"],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "ticket": { "type": "string" },
                    "expires_in_ms": { "type": "integer" }
                }),
                &["ticket", "expires_in_ms"],
            )),
            actions: Vec::new(),
        },
    );
    methods.insert(
        "upload_begin".into(),
        BlockMethodSpec {
            description: Some(
                "Prepare to receive files and directories over a rex.data.bytes.v1 data stream."
                    .into(),
            ),
            input_schema: Some(obj_schema(
                json!({
                    "ref": { "type": "string" },
                    "path": { "type": "string" }
                }),
                &["ref", "path"],
            )),
            output_schema: Some(obj_schema(
                json!({
                    "ticket": { "type": "string" },
                    "expires_in_ms": { "type": "integer" }
                }),
                &["ticket", "expires_in_ms"],
            )),
            actions: Vec::new(),
        },
    );
    BlockCreator {
        name: FS_CREATOR.to_string(),
        title: "Filesystem".to_string(),
        description: "File transfer block creator for streaming downloads and uploads.".to_string(),
        flavors: vec![Flavor {
            name: "fs".to_string(),
            flavor: FS_FLAVOR.to_string(),
            title: "Filesystem Transfer".to_string(),
            description: "Streams files and directories over /ws/data.".to_string(),
            options_schema: Some(json!({ "type": "object" })),
        }],
        api: BlockApi {
            methods,
            events: BTreeMap::new(),
        },
        host_id,
        features: vec!["data_stream".into()],
    }
}

pub fn tunnel_block_creator(host_id: HostId) -> BlockCreator {
    let mut methods = BTreeMap::new();
    methods.insert(
        "info".into(),
        BlockMethodSpec {
            description: Some("Get the tunnel block's mode, listen address, and target address.".into()),
            input_schema: Some(empty_obj_schema()),
            output_schema: Some(obj_schema(
                json!({
                    "mode": { "type": "string", "enum": ["dial", "listen"] },
                    "listen": { "type": "string" },
                    "target": { "type": "string" }
                }),
                &["mode"],
            )),
            actions: Vec::new(),
        },
    );
    BlockCreator {
        name: TUNNEL_CREATOR.to_string(),
        title: "Tunnel".to_string(),
        description: "TCP port-forwarding tunnel block creator (dial and listen modes).".to_string(),
        flavors: vec![
            Flavor {
                name: "dial".to_string(),
                flavor: TUNNEL_DIAL_FLAVOR.to_string(),
                title: "Dial Tunnel".to_string(),
                description: "Forward connections to a TCP address reachable from this server.".to_string(),
                options_schema: Some(obj_schema(
                    json!({
                        "host": { "type": "string" },
                        "port": { "type": "integer", "minimum": 1, "maximum": 65535 }
                    }),
                    &["port"],
                )),
            },
            Flavor {
                name: "listen".to_string(),
                flavor: TUNNEL_LISTEN_FLAVOR.to_string(),
                title: "Listen Tunnel".to_string(),
                description: "Bind a TCP listener on this server and forward accepted streams.".to_string(),
                options_schema: Some(obj_schema(
                    json!({
                        "bind": { "type": "string" },
                        "port": { "type": "integer", "minimum": 0, "maximum": 65535 }
                    }),
                    &[],
                )),
            },
        ],
        api: BlockApi {
            methods,
            events: BTreeMap::new(),
        },
        host_id,
        features: vec!["tcp".into(), "data_stream".into()],
    }
}

pub fn file_block_creator(host_id: HostId) -> BlockCreator {
    BlockCreator {
        name: FILE_CREATOR.to_string(),
        title: "Files".to_string(),
        description: "Virtual remote file browser and preview panel (zero-PTY).".to_string(),
        flavors: vec![Flavor {
            name: "file".to_string(),
            flavor: FILE_FLAVOR.to_string(),
            title: "File Browser".to_string(),
            description: "Browse, preview, and edit remote files inside any split or floating pane.".to_string(),
            options_schema: Some(json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Initial directory or file path (stored in panel_config.path)." }
                }
            })),
        }],
        api: BlockApi {
            methods: BTreeMap::new(),
            events: BTreeMap::new(),
        },
        host_id,
        features: vec!["virtual".into(), "panel_config".into()],
    }
}

pub fn browser_block_creator(host_id: HostId) -> BlockCreator {
    BlockCreator {
        name: BROWSER_CREATOR.to_string(),
        title: "Browser".to_string(),
        description: "Virtual embedded web browser and localhost preview panel (zero-PTY).".to_string(),
        flavors: vec![Flavor {
            name: "browser".to_string(),
            flavor: BROWSER_FLAVOR.to_string(),
            title: "Embedded Browser".to_string(),
            description: "Render web apps and dev servers inside any split or floating pane.".to_string(),
            options_schema: Some(json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Initial URL (stored in panel_config.url)." }
                }
            })),
        }],
        api: BlockApi {
            methods: BTreeMap::new(),
            events: BTreeMap::new(),
        },
        host_id,
        features: vec!["virtual".into(), "panel_config".into()],
    }
}

/// Return all block creators sorted by `name` (Rex ordering contract).
pub fn all_block_creators(host_id: HostId) -> Vec<BlockCreator> {
    let mut creators = vec![
        fs_block_creator(host_id.clone()),
        tunnel_block_creator(host_id.clone()),
        browser_block_creator(host_id.clone()),
        file_block_creator(host_id.clone()),
        kore_terminal_creator(host_id),
    ];
    creators.sort_by(|a, b| a.name.cmp(&b.name));
    creators
}

/// Build `ClientActionInfo` entries for all terminal block methods/actions (used by `client.keymap`).
pub fn server_block_action_infos() -> Vec<ClientActionInfo> {
    let api = terminal_block_api();
    let mut out = Vec::new();
    for (mname, mspec) in api.methods {
        let full = format!("{TERMINAL_CREATOR}.{mname}");
        let first_act = mspec.actions.first();
        out.push(ClientActionInfo {
            name: full,
            kind: Some("block".into()),
            title: first_act.map(|a| a.title.clone()),
            description: mspec.description,
            category: first_act.and_then(|a| a.category.clone()),
            keywords: first_act.and_then(|a| a.keywords.clone()),
            args: mspec.input_schema,
            repeats: first_act.and_then(|a| a.repeats),
            source: None,
        });
    }
    out
}

fn serialize_block_type(creator: &BlockCreator) -> Value {
    let mut methods = serde_json::Map::new();
    for (mname, mspec) in &creator.api.methods {
        let full = format!("{}.{mname}", creator.name);
        let mut entry = serde_json::Map::new();
        entry.insert("name".into(), json!(mname));
        if let Some(ref desc) = mspec.description {
            entry.insert("description".into(), json!(desc));
        }
        entry.insert("invoke".into(), json!({ "method": full }));
        if let Some(ref inp) = mspec.input_schema {
            entry.insert("args_schema".into(), inp.clone());
            entry.insert("input_schema".into(), inp.clone());
        }
        if let Some(ref out) = mspec.output_schema {
            entry.insert("output_schema".into(), out.clone());
        }
        if !mspec.actions.is_empty() {
            entry.insert("actions".into(), json!(mspec.actions));
        }
        methods.insert(mname.clone(), Value::Object(entry));
    }
    let flavors: Vec<&str> = creator.flavors.iter().map(|f| f.flavor.as_str()).collect();
    json!({
        "creator": creator.name,
        "title": creator.title,
        "description": creator.description,
        "flavors": flavors,
        "methods": methods,
        "events": creator.api.events,
    })
}

pub fn build_help_all() -> Value {
    let methods: serde_json::Map<String, Value> = METHODS
        .iter()
        .map(|m: &MethodSpec| {
            let (desc, input_schema, output_schema) = control_method_meta(m.name);
            (
                m.name.to_string(),
                json!({
                    "name": m.name,
                    "description": desc,
                    "invoke": { "method": m.name },
                    "input_schema": input_schema,
                    "output_schema": output_schema,
                    "ordered": m.ordered,
                    "surface": match m.surface {
                        Surface::Both => "both",
                        Surface::WsOnly => "ws_only",
                    },
                }),
            )
        })
        .collect();

    let creators = all_block_creators(HostId::default());
    let mut block_types = serde_json::Map::new();
    for c in &creators {
        block_types.insert(c.name.clone(), serialize_block_type(c));
    }

    json!({
        "methods": methods,
        "block_types": block_types,
    })
}
