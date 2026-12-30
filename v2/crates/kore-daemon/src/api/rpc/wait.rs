//! `block.wait`: event-driven wait for a local terminal block's semantic
//! transitions (`prompt`, `command_finished`, `exit`), without polling.
//!
//! The handler subscribes to the PTY manager's semantic event stream BEFORE
//! observing current state, so a transition that lands between the state
//! check and the wait loop is never lost. Command lines carried on the wire
//! remain untrusted terminal output.

use std::time::{Duration, Instant};

use kore_proto::model::BlockStatus;
use kore_proto::object_model::{
    is_terminal_block, parse_payload, BlockId, ErrorCode, LastExit, MethodSpec, RpcError, SessionId,
};
use kore_proto::terminal_event::{
    CommandHistorySnapshot, CommandRecord, COMMAND_TRUST_UNTRUSTED_TERMINAL_OUTPUT,
};
use kore_pty::SemanticEvent;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::auth::AuthContext;
use crate::server::DaemonState;
use super::{check_session_and_attach, check_share_scope_fields, RpcOrigin};

const DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;
const MIN_WAIT_TIMEOUT_MS: u64 = 1;
const MAX_WAIT_TIMEOUT_MS: u64 = 300_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WaitUntil {
    Prompt,
    CommandFinished,
    Exit,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockWaitRequest {
    session_id: SessionId,
    block_id: BlockId,
    until: WaitUntil,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

pub(super) async fn handle_block_wait(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let outcome = run_block_wait(st, auth, origin, spec, payload).await;
    st.model_store
        .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
    outcome
}

async fn run_block_wait(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let started = Instant::now();
    let req: BlockWaitRequest = parse_payload(payload)?;
    check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id))?;

    let store_last_exit: Option<LastExit> = st.model_store.read_locked(|store| {
        check_session_and_attach(
            st,
            store,
            origin,
            spec.name,
            spec.attach,
            Some(&req.session_id),
        )?;
        let Some(blk) = store
            .block(&req.block_id)
            .filter(|b| b.session_id == req.session_id)
        else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no block {} in session {}", req.block_id, req.session_id),
            ));
        };
        if !is_terminal_block(&blk.creator_name, &blk.flavor) {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!(
                    "block {} (flavor {:?}) is not a terminal block",
                    req.block_id, blk.flavor
                ),
            ));
        }
        if !store.is_local(blk) {
            return Err(RpcError::new(
                ErrorCode::NotSupported,
                format!(
                    "block.wait only supports local terminal blocks; {} is remote",
                    req.block_id
                ),
            ));
        }
        Ok(blk.last_exit.clone())
    })?;

    let timeout_ms = req
        .timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .clamp(MIN_WAIT_TIMEOUT_MS, MAX_WAIT_TIMEOUT_MS);

    // Subscribe BEFORE observing current state so no transition can be lost
    // between the state check and entering the event loop.
    let mut rx = st.pty.subscribe_semantic_events();
    let snapshot = st
        .pty
        .command_history(req.block_id.as_str())
        .unwrap_or_default();
    let block_id = req.block_id.as_str();

    let target = match req.until {
        WaitUntil::Prompt => {
            if is_prompt_ready(&snapshot) {
                return Ok(prompt_ready_result(block_id, 0));
            }
            WaitTarget::Prompt
        }
        WaitUntil::CommandFinished => {
            let has_running = snapshot.running_command.is_some();
            let running_index = snapshot
                .commands
                .iter()
                .rev()
                .find(|c| c.running)
                .map(|c| c.index);
            let next_index = snapshot
                .commands
                .iter()
                .map(|c| c.index)
                .max()
                .map_or(0, |max| max + 1);
            WaitTarget::CommandFinished {
                has_running,
                running_index,
                next_index,
            }
        }
        WaitUntil::Exit => {
            if let Some(exit_code) = current_exit_state(st, &req.block_id, store_last_exit.as_ref())
            {
                return Ok(exited_result(block_id, 0, exit_code));
            }
            WaitTarget::Exit
        }
    };

    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(event)) => {
                if event.block_id() != block_id {
                    continue;
                }
                match (&target, event) {
                    (WaitTarget::Prompt, SemanticEvent::PromptReady { .. }) => {
                        return Ok(prompt_ready_result(block_id, waited_ms(started)));
                    }
                    (
                        WaitTarget::CommandFinished { .. },
                        SemanticEvent::CommandFinished { record, .. },
                    ) => {
                        if command_matches(&target, &record) {
                            return Ok(command_finished_result(
                                block_id,
                                waited_ms(started),
                                &record,
                            ));
                        }
                    }
                    (WaitTarget::Exit, SemanticEvent::BlockExited { exit_code, .. }) => {
                        return Ok(exited_result(block_id, waited_ms(started), exit_code));
                    }
                    _ => {}
                }
            }
            Ok(Err(RecvError::Lagged(_))) => {
                // Events were missed; reconcile against current observable state.
                if let Some(result) = resync_wait(
                    st,
                    &req.block_id,
                    &target,
                    store_last_exit.as_ref(),
                    started,
                ) {
                    return Ok(result);
                }
            }
            Ok(Err(RecvError::Closed)) => {
                return Err(RpcError::new(
                    ErrorCode::Internal,
                    "semantic event stream closed",
                ));
            }
            Err(_elapsed) => {
                return Err(RpcError::new(
                    ErrorCode::Timeout,
                    format!("wait timed out after {timeout_ms}ms"),
                ));
            }
        }
    }
}

enum WaitTarget {
    Prompt,
    CommandFinished {
        has_running: bool,
        running_index: Option<u64>,
        next_index: u64,
    },
    Exit,
}

/// A prompt is ready when the tracker has observed a prompt and no command is
/// running, and the prompt is not older than the last finished command (an
/// OSC 133;D without a following 133;A is a finished command awaiting the next
/// prompt, not a ready prompt).
fn is_prompt_ready(snapshot: &CommandHistorySnapshot) -> bool {
    if snapshot.running_command.is_some() {
        return false;
    }
    let Some(prompt_at_secs) = snapshot.last_prompt_at else {
        return false;
    };
    let last_ended_secs = snapshot
        .commands
        .iter()
        .filter_map(|c| c.ended_at_ms)
        .max()
        .map(|ms| ms / 1000);
    match last_ended_secs {
        Some(ended_secs) => prompt_at_secs >= ended_secs,
        None => true,
    }
}

fn command_matches(target: &WaitTarget, record: &CommandRecord) -> bool {
    match target {
        WaitTarget::CommandFinished {
            has_running: true,
            running_index: Some(index),
            ..
        } => record.index == *index,
        WaitTarget::CommandFinished {
            has_running: true,
            running_index: None,
            ..
        } => true,
        WaitTarget::CommandFinished {
            has_running: false,
            next_index,
            ..
        } => record.index >= *next_index,
        _ => false,
    }
}

/// `Some(exit_code)` if the block has already exited (`None` inside for an
/// unexpected exit or kill with no reported code).
fn current_exit_state(
    st: &DaemonState,
    block_id: &BlockId,
    store_last_exit: Option<&LastExit>,
) -> Option<Option<i32>> {
    if let Some(info) = st.pty.get_block(block_id.as_str()) {
        if info.status == BlockStatus::Exited {
            return Some(
                info.exit_code
                    .or_else(|| store_last_exit.map(|le| le.exit_code)),
            );
        }
        return None;
    }
    if let Some(le) = store_last_exit {
        return Some(Some(le.exit_code));
    }
    st.runtime.get_recent_exit(block_id).map(Some)
}

fn resync_wait(
    st: &DaemonState,
    block_id: &BlockId,
    target: &WaitTarget,
    store_last_exit: Option<&LastExit>,
    started: Instant,
) -> Option<Value> {
    let id = block_id.as_str();
    match target {
        WaitTarget::Prompt => {
            let snapshot = st.pty.command_history(id).unwrap_or_default();
            is_prompt_ready(&snapshot).then(|| prompt_ready_result(id, waited_ms(started)))
        }
        WaitTarget::CommandFinished { .. } => {
            let snapshot = st.pty.command_history(id).unwrap_or_default();
            snapshot
                .commands
                .iter()
                .rev()
                .find(|c| !c.running && command_matches(target, c))
                .map(|record| command_finished_result(id, waited_ms(started), record))
        }
        WaitTarget::Exit => current_exit_state(st, block_id, store_last_exit)
            .map(|exit_code| exited_result(id, waited_ms(started), exit_code)),
    }
}

fn waited_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

fn prompt_ready_result(block_id: &str, waited_ms: u64) -> Value {
    json!({
        "ok": true,
        "event": "prompt_ready",
        "block_id": block_id,
        "waited_ms": waited_ms,
        "untrusted": true,
        "trust": COMMAND_TRUST_UNTRUSTED_TERMINAL_OUTPUT,
    })
}

fn command_finished_result(block_id: &str, waited_ms: u64, record: &CommandRecord) -> Value {
    json!({
        "ok": true,
        "event": "command_finished",
        "block_id": block_id,
        "waited_ms": waited_ms,
        "command": record.command,
        "exit_code": record.exit_code,
        "index": record.index,
        "duration_ms": record.duration_ms,
        "untrusted": true,
        "trust": COMMAND_TRUST_UNTRUSTED_TERMINAL_OUTPUT,
    })
}

fn exited_result(block_id: &str, waited_ms: u64, exit_code: Option<i32>) -> Value {
    json!({
        "ok": true,
        "event": "exited",
        "block_id": block_id,
        "waited_ms": waited_ms,
        "exit_code": exit_code,
        "untrusted": true,
        "trust": COMMAND_TRUST_UNTRUSTED_TERMINAL_OUTPUT,
    })
}
