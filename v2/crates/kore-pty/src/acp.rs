//! Universal ACP (Agent Client Protocol, JSON-RPC 2.0 over stdio) bridge helpers.
//!
//! Enables ANY ACP-compliant coding agent (`claude-code-acp`, `codex-acp`, `opencode acp`,
//! `gemini --experimental-acp`, `goose acp`, `agy`, or any custom ACP server) to integrate
//! natively with Kore terminals:
//! - Live ACP `session/update` & `session/request_permission` -> OSC 7501 (Program Status),
//!   OSC 9;4 (ConEmu/Ghostty progress bar), OSC 777 (desktop notification), and signed
//!   OSC 7577 (Program Resume Protocol on `session/new` / `session/load`).
//! - Automatic `initialize` capability augmentation (`clientCapabilities.terminal = true`)
//!   so ACP agents can execute commands directly inside Kore terminal blocks.
//! - Automatic Kore terminal context injection into `session/prompt`.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::agent_inject::{
    format_osc7501, format_osc7577_signed, format_osc777, format_osc9_4,
};

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn acp_resume_command(app: &str, session_id: &str) -> Vec<String> {
    match app {
        "codex" => vec!["codex".into(), "resume".into(), session_id.into()],
        "opencode" => vec!["opencode".into(), "-s".into(), session_id.into()],
        "pi" => vec!["pi".into(), "--session".into(), session_id.into()],
        other => vec![other.into(), "--resume".into(), session_id.into()],
    }
}

/// Tracked outbound client -> agent JSON-RPC request types so we can correlate responses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpRequestKind {
    Initialize,
    SessionNew,
    SessionLoad,
    SessionPrompt,
    Other(String),
}

/// Normalize a JSON-RPC `id` (number or string) to a stable map key.
pub fn jsonrpc_id_key(id: &Value) -> Option<String> {
    match id {
        Value::String(s) => Some(format!("s:{s}")),
        Value::Number(n) => Some(format!("n:{n}")),
        _ => None,
    }
}

/// Return the ACP terminal method name if `msg` is an agent-to-client `terminal/*` request.
pub fn acp_terminal_method(msg: &Value) -> Option<&str> {
    let method = msg.get("method").and_then(Value::as_str)?;
    if msg.get("id").is_none() {
        return None;
    }
    match method {
        "terminal/create"
        | "terminal/output"
        | "terminal/wait_for_exit"
        | "terminal/kill"
        | "terminal/release" => Some(method),
        _ => None,
    }
}

/// Ensure `params.clientCapabilities.terminal = true` on an ACP `initialize` request.
/// Returns `true` if the message was an `initialize` request and was augmented.
pub fn augment_initialize_request(msg: &mut Value) -> bool {
    if msg.get("method").and_then(Value::as_str) != Some("initialize") {
        return false;
    }
    let Some(obj) = msg.as_object_mut() else {
        return false;
    };
    let params = obj
        .entry("params")
        .or_insert_with(|| json!({}));
    if !params.is_object() {
        *params = json!({});
    }
    let caps = params
        .as_object_mut()
        .unwrap()
        .entry("clientCapabilities")
        .or_insert_with(|| json!({}));
    if !caps.is_object() {
        *caps = json!({});
    }
    caps.as_object_mut()
        .unwrap()
        .insert("terminal".into(), Value::Bool(true));
    true
}

/// Inject concise Kore terminal awareness into an ACP `session/prompt` request's `prompt`
/// content block array (idempotent: skips if already injected).
pub fn inject_kore_context_into_prompt(msg: &mut Value, context_text: &str) -> bool {
    if context_text.trim().is_empty() {
        return false;
    }
    if msg.get("method").and_then(Value::as_str) != Some("session/prompt") {
        return false;
    }
    let Some(params) = msg.get_mut("params").and_then(Value::as_object_mut) else {
        return false;
    };
    let Some(prompt) = params.get_mut("prompt").and_then(Value::as_array_mut) else {
        return false;
    };
    let already = prompt.iter().any(|item| {
        item.get("text")
            .and_then(Value::as_str)
            .is_some_and(|t| t.contains("Kore terminal") || t.contains("KORE_BLOCK="))
    });
    if already {
        return false;
    }
    prompt.insert(
        0,
        json!({
            "type": "text",
            "text": format!("[Kore Terminal Context]\n{}\n", context_text.trim()),
        }),
    );
    true
}

/// Stateful ACP JSON-RPC 2.0 -> Kore OSC bridge.
#[derive(Debug)]
pub struct AcpOscBridge {
    agent_app: String,
    osc7577_token: Option<String>,
    agent_pid: u32,
    cwd: Option<String>,
    session_id: Option<String>,
    pending_requests: HashMap<String, AcpRequestKind>,
    last_progress: Option<u8>,
}

impl AcpOscBridge {
    pub fn new(
        agent_app: impl Into<String>,
        osc7577_token: Option<String>,
        agent_pid: u32,
        cwd: Option<String>,
    ) -> Self {
        Self {
            agent_app: agent_app.into(),
            osc7577_token: osc7577_token.filter(|s| !s.trim().is_empty()),
            agent_pid,
            cwd: cwd.filter(|s| !s.trim().is_empty()),
            session_id: None,
            pending_requests: HashMap::new(),
            last_progress: None,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    fn build_resume_osc(&self, sid: &str) -> Option<String> {
        let tok = self.osc7577_token.as_deref()?;
        let cmd = acp_resume_command(&self.agent_app, sid);
        Some(format_osc7577_signed(
            tok,
            sid,
            &self.agent_app,
            Some(sid),
            &cmd,
            self.cwd.as_deref(),
            self.agent_pid,
            unix_now_secs(),
        ))
    }

    /// Observe an outbound client -> agent JSON-RPC message.
    /// Returns any OSC sequences that should be emitted immediately (e.g. `working` on `session/prompt`).
    pub fn observe_client_message(&mut self, msg: &Value) -> Vec<String> {
        let mut out = Vec::new();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            return out;
        };
        let kind = match method {
            "initialize" => AcpRequestKind::Initialize,
            "session/new" => AcpRequestKind::SessionNew,
            "session/load" => AcpRequestKind::SessionLoad,
            "session/prompt" => AcpRequestKind::SessionPrompt,
            other => AcpRequestKind::Other(other.to_string()),
        };
        if let Some(key) = msg.get("id").and_then(jsonrpc_id_key) {
            self.pending_requests.insert(key, kind.clone());
        }
        if kind == AcpRequestKind::SessionPrompt {
            out.push(format_osc7501(
                "acp",
                "working",
                Some("prompt"),
                None,
                Some(&self.agent_app),
                None,
                Some("Processing prompt"),
            ));
        }
        out
    }

    /// Observe an inbound agent -> client JSON-RPC message (notification, request, or response)
    /// and emit corresponding Kore OSC sequences (OSC 7501, OSC 9;4, OSC 7577, OSC 777).
    pub fn process_agent_message(&mut self, msg: &Value) -> Vec<String> {
        let mut out = Vec::new();

        // 1. Agent-initiated notification or request (`method` present)
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            match method {
                "session/update" => self.handle_session_update(msg.get("params"), &mut out),
                "session/request_permission" => {
                    self.handle_request_permission(msg.get("params"), &mut out)
                }
                _ => {}
            }
            return out;
        }

        // 2. Response to a previously recorded client request
        let Some(id_key) = msg.get("id").and_then(jsonrpc_id_key) else {
            return out;
        };
        let Some(req_kind) = self.pending_requests.remove(&id_key) else {
            return out;
        };

        if let Some(err) = msg.get("error") {
            let err_msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("ACP error");
            out.push(format_osc7501(
                "acp",
                "error",
                Some("acp"),
                None,
                Some(&self.agent_app),
                None,
                Some(err_msg),
            ));
            if self.last_progress.take().is_some() {
                out.push(format_osc9_4(2, Some(100)));
            }
            return out;
        }

        let Some(result) = msg.get("result") else {
            return out;
        };

        match req_kind {
            AcpRequestKind::SessionNew | AcpRequestKind::SessionLoad => {
                if let Some(sid) = result
                    .get("sessionId")
                    .or_else(|| result.get("session_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.session_id = Some(sid.to_string());
                    if let Some(osc) = self.build_resume_osc(sid) {
                        out.push(osc);
                    }
                }
            }
            AcpRequestKind::SessionPrompt => {
                let stop_reason = result
                    .get("stopReason")
                    .or_else(|| result.get("stop_reason"))
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn");
                let state = match stop_reason {
                    "cancelled" => "idle",
                    "refusal" => "blocked",
                    _ => "done",
                };
                out.push(format_osc7501(
                    "acp",
                    state,
                    Some("turn"),
                    None,
                    Some(&self.agent_app),
                    None,
                    Some(stop_reason),
                ));
                if self.last_progress.take().is_some() {
                    out.push(format_osc9_4(0, Some(0)));
                }
            }
            AcpRequestKind::Initialize | AcpRequestKind::Other(_) => {}
        }

        out
    }

    fn handle_session_update(&mut self, params: Option<&Value>, out: &mut Vec<String>) {
        let Some(params) = params else {
            return;
        };
        if let Some(sid) = params
            .get("sessionId")
            .or_else(|| params.get("session_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if self.session_id.as_deref() != Some(sid) {
                self.session_id = Some(sid.to_string());
                if let Some(osc) = self.build_resume_osc(sid) {
                    out.push(osc);
                }
            }
        }
        let Some(update) = params.get("update") else {
            return;
        };
        let kind = update
            .get("sessionUpdate")
            .or_else(|| update.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "agent_thought_chunk" => {
                out.push(format_osc7501(
                    "acp",
                    "working",
                    Some("thinking"),
                    None,
                    Some(&self.agent_app),
                    None,
                    Some("Thinking"),
                ));
            }
            "agent_message_chunk" => {
                out.push(format_osc7501(
                    "acp",
                    "working",
                    Some("responding"),
                    None,
                    Some(&self.agent_app),
                    None,
                    None,
                ));
            }
            "tool_call" | "tool_call_update" => {
                let title = update.get("title").and_then(Value::as_str);
                let tool_kind = update.get("kind").and_then(Value::as_str).unwrap_or("tool");
                let status = update.get("status").and_then(Value::as_str).unwrap_or("in_progress");
                let state = match status {
                    "failed" | "error" => "error",
                    _ => "working",
                };
                out.push(format_osc7501(
                    "acp",
                    state,
                    Some(tool_kind),
                    None,
                    Some(&self.agent_app),
                    title,
                    Some(status),
                ));
            }
            "plan" => {
                if let Some(entries) = update.get("entries").and_then(Value::as_array) {
                    let total = entries.len();
                    if total > 0 {
                        let done = entries
                            .iter()
                            .filter(|e| {
                                e.get("status")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| s == "completed" || s == "done")
                            })
                            .count();
                        let pct = ((done * 100) / total).min(100) as u8;
                        self.last_progress = Some(pct);
                        out.push(format_osc9_4(1, Some(pct)));
                        let active_title = entries
                            .iter()
                            .find(|e| {
                                e.get("status")
                                    .and_then(Value::as_str)
                                    .is_some_and(|s| s == "in_progress")
                            })
                            .and_then(|e| e.get("content").and_then(Value::as_str));
                        let summary = format!("{done}/{total} ({pct}%)");
                        out.push(format_osc7501(
                            "acp",
                            "working",
                            Some("plan"),
                            Some(pct),
                            Some(&self.agent_app),
                            active_title,
                            Some(&summary),
                        ));
                    }
                }
            }
            "current_mode_update" => {
                let mode = update
                    .get("currentModeId")
                    .or_else(|| update.get("modeId"))
                    .and_then(Value::as_str);
                let summary = mode.map(|m| format!("mode:{m}"));
                out.push(format_osc7501(
                    "acp",
                    "working",
                    Some("mode"),
                    None,
                    Some(&self.agent_app),
                    None,
                    summary.as_deref(),
                ));
            }
            _ => {}
        }
    }

    fn handle_request_permission(&mut self, params: Option<&Value>, out: &mut Vec<String>) {
        let title = params
            .and_then(|p| p.get("toolCall"))
            .and_then(|tc| tc.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("Approval requested");
        out.push(format_osc7501(
            "acp",
            "blocked",
            Some("permission"),
            None,
            Some(&self.agent_app),
            Some(title),
            Some("Waiting for approval"),
        ));
        out.push(format_osc777(
            &format!("Kore ({})", self.agent_app),
            &format!("Approval needed: {title}"),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine as _;

    #[test]
    fn augment_initialize_sets_terminal_capability_preserving_existing() {
        let mut msg = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": true }
                }
            }
        });
        assert!(augment_initialize_request(&mut msg));
        assert_eq!(msg["params"]["clientCapabilities"]["terminal"], true);
        assert_eq!(msg["params"]["clientCapabilities"]["fs"]["readTextFile"], true);
    }

    #[test]
    fn inject_kore_context_prepends_text_block_once() {
        let mut msg = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": "s1",
                "prompt": [{"type": "text", "text": "Fix the build"}]
            }
        });
        assert!(inject_kore_context_into_prompt(
            &mut msg,
            "Running in Kore terminal (KORE_BLOCK=block:abc)."
        ));
        let arr = msg["params"]["prompt"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert!(arr[0]["text"].as_str().unwrap().contains("KORE_BLOCK=block:abc"));
        assert_eq!(arr[1]["text"], "Fix the build");
        // Idempotent second call
        assert!(!inject_kore_context_into_prompt(
            &mut msg,
            "Running in Kore terminal (KORE_BLOCK=block:abc)."
        ));
    }

    #[test]
    fn acp_bridge_emits_osc7577_osc7501_osc9_4_and_osc777() {
        let mut bridge = AcpOscBridge::new(
            "codex",
            Some("tok-acp-secret".into()),
            4242,
            Some("/tmp/ws".into()),
        );

        // 1. session/new request + response -> signed OSC 7577
        let req_new = json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {}});
        assert!(bridge.observe_client_message(&req_new).is_empty());
        let resp_new = json!({"jsonrpc": "2.0", "id": 1, "result": {"sessionId": "acp-sess-99"}});
        let osc_new = bridge.process_agent_message(&resp_new);
        assert_eq!(bridge.session_id(), Some("acp-sess-99"));
        assert!(osc_new.iter().any(|s| s.starts_with("\x1b]7577;") && s.contains("acp-sess-99")));

        // 2. session/prompt -> immediate working OSC 7501
        let req_prompt = json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt", "params": {}});
        let osc_start = bridge.observe_client_message(&req_prompt);
        assert!(osc_start.iter().any(|s| s.starts_with("\x1b]7501;") && s.contains("state=working")));

        // 3. session/update tool_call -> OSC 7501 with base64 title
        let upd_tool = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-99",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "tc1",
                    "title": "cargo test",
                    "kind": "execute",
                    "status": "in_progress"
                }
            }
        });
        let osc_tool = bridge.process_agent_message(&upd_tool);
        let title_b64 = B64.encode("cargo test");
        assert!(osc_tool
            .iter()
            .any(|s| s.contains("state=working") && s.contains(&format!("title={title_b64}"))));

        // 4. session/update plan -> OSC 9;4 (50%) + OSC 7501
        let upd_plan = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "acp-sess-99",
                "update": {
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "Read code", "status": "completed"},
                        {"content": "Run tests", "status": "in_progress"}
                    ]
                }
            }
        });
        let osc_plan = bridge.process_agent_message(&upd_plan);
        assert!(osc_plan.iter().any(|s| s == "\x1b]9;4;1;50\x1b\\"));
        assert!(osc_plan
            .iter()
            .any(|s| s.starts_with("\x1b]7501;") && s.contains("state=working") && s.contains("progress=50")));

        // 5. session/request_permission -> OSC 7501 blocked + OSC 777
        let req_perm = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "session/request_permission",
            "params": {
                "sessionId": "acp-sess-99",
                "toolCall": {"title": "rm -rf build"}
            }
        });
        let osc_perm = bridge.process_agent_message(&req_perm);
        assert!(osc_perm
            .iter()
            .any(|s| s.starts_with("\x1b]7501;") && s.contains("state=blocked") && s.contains("kind=permission")));
        assert!(osc_perm
            .iter()
            .any(|s| s.starts_with("\x1b]777;notify;") && s.contains("rm -rf build")));

        // 6. session/prompt response -> OSC 7501 done + OSC 9;4 clear
        let resp_prompt = json!({"jsonrpc": "2.0", "id": 2, "result": {"stopReason": "end_turn"}});
        let osc_done = bridge.process_agent_message(&resp_prompt);
        assert!(osc_done.iter().any(|s| s.starts_with("\x1b]7501;") && s.contains("state=done")));
        assert!(osc_done.iter().any(|s| s == "\x1b]9;4;0;0\x1b\\"));
    }

    #[test]
    fn acp_terminal_method_detects_all_five_methods() {
        for m in [
            "terminal/create",
            "terminal/output",
            "terminal/wait_for_exit",
            "terminal/kill",
            "terminal/release",
        ] {
            let msg = json!({"jsonrpc": "2.0", "id": 7, "method": m, "params": {}});
            assert_eq!(acp_terminal_method(&msg), Some(m));
        }
        let notif = json!({"jsonrpc": "2.0", "method": "terminal/create", "params": {}});
        assert_eq!(acp_terminal_method(&notif), None);
    }
}
