use kore_proto::object_model::{parse_payload, BlockCloseRequest, BlockEntity, BlockId,
    BlockRequest, CloseWindowRequest, ErrorCode, FloatBlockRequest, FocusDirectionRequest,
    FocusHistoryReverseRequest, FocusHistoryReverseResponse, FocusPlace, FocusWindowRequest,
    LayerRequest, MethodSpec, MoveBlockRequest, MoveWindowRequest, ResizeLayerRequest,
    ResizePaneRequest, RestackLayerRequest, RpcError, SessionDestroyRequest, SessionMoveRequest,
    SessionSetLabelRequest, SetBlockConfigRequest, SetBlockLabelRequest, SetLayerStateRequest,
    SetWindowLabelRequest, StoreChange, SwapBlocksRequest, TransferWindowRequest, WrapRequest,
    ZoomBlockRequest};
use serde_json::{json, Value};
use crate::auth::AuthContext;
use crate::object_ops::{op_block_close, op_close_layer, op_close_window, op_detach_block,
    op_float_block, op_focus_block, op_focus_direction, op_focus_step_pane, op_focus_step_window,
    op_focus_window, op_move_block, op_move_window, op_resize_layer, op_resize_pane,
    op_restack_layer, op_session_destroy, op_session_move, op_session_set_label,
    op_set_block_config, op_set_block_label, op_set_layer_state, op_set_window_label,
    op_swap_blocks, op_transfer_window, op_zoom_block};
use crate::runtime_state::UndoItem;
use crate::server::DaemonState;
use super::create::{handle_new_block, handle_new_layer, handle_new_split, handle_new_window, handle_session_create, handle_undo_close, run_revision_op};
use super::client::{handle_block_event, handle_client_action, handle_client_key, handle_client_perform};
use super::projection::dispatch_readonly_or_runtime;
use super::remote::cleanup_killed_ptys;
use super::dispatch_table::{control_dispatch_class, DispatchClass};
use super::terminal::handle_block_method_rpc;
use super::wait::handle_block_wait;
use super::{RpcOrigin, check_session_and_attach, is_ws_attached_to_session, to_json};

/// Route one control method by its registry-driven [`DispatchClass`].
///
/// Unknown names are rejected with `method_not_found`; classified methods keep
/// dispatching to their existing handlers.
pub(super) async fn dispatch_control_method(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    match control_dispatch_class(spec.name) {
        Some(DispatchClass::Async) => dispatch_async_method(st, auth, origin, spec, payload).await,
        Some(DispatchClass::Mutate) => dispatch_mutating_method(st, auth, origin, spec, payload).await,
        Some(DispatchClass::ReadOnly) => dispatch_readonly_method(st, auth, origin, spec, payload).await,
        None => Err(unhandled_control_method(spec.name)),
    }
}

fn unhandled_control_method(name: &str) -> RpcError {
    RpcError::new(
        ErrorCode::MethodNotFound,
        format!("unhandled method {name:?}"),
    )
}

// -----------------------------------------------------------------------
// A. Async / PTY-spawning methods (must NOT hold `store_lock` across I/O)
// -----------------------------------------------------------------------
async fn dispatch_async_method(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let name = spec.name;
    match name {
        "session.create" => return handle_session_create(st, auth, origin, payload).await,
        "session.new_window" => return handle_new_window(st, auth, origin, spec, payload).await,
        "session.new_split" => return handle_new_split(st, auth, origin, spec, payload).await,
        "session.new_layer" => return handle_new_layer(st, auth, origin, spec, payload).await,
        "session.new_block" => return handle_new_block(st, auth, origin, spec, payload).await,
        "client.perform" => return handle_client_perform(st, auth, origin, payload).await,
        "client.action" => return handle_client_action(st, auth, origin, spec, payload).await,
        "client.key" => return handle_client_key(st, auth, origin, spec, payload).await,
        "block.event" => return handle_block_event(st, auth, origin, spec, payload).await,
        "block.method" => return handle_block_method_rpc(st, auth, origin, spec, payload).await,
        "block.wait" => return handle_block_wait(st, auth, origin, spec, payload).await,
        _ => return Err(unhandled_control_method(name)),
    }
}

// -----------------------------------------------------------------------
// B. Synchronous mutating methods (atomic under `ModelStore::mutate_and_commit`)
// -----------------------------------------------------------------------
async fn dispatch_mutating_method(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let name = spec.name;
    match name {
        // `batch.apply` replays synchronous mutating methods; it is classified as
        // `Mutate` even though it awaits each inner dispatch.
        "batch.apply" => return super::batch::handle_batch_apply(st, auth, origin, payload).await,
        "session.destroy" => {
            // Universal Invariant I3: blast-radius guard is ON by default (opt-out only via
            // KORE_PROTECT_DEFAULT_SESSION=0). Destroying `default` with live blocks, or
            // permanently destroying a multi-block / active-agent session, requires a valid
            // single-use 2FA `X-Kore-Confirm` token.
            let guard_enabled = std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            let ws_cid = origin.ws_client_id().map(|c| c.0.clone());
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::Unrevisioned,
                |store| {
                    let req: SessionDestroyRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let target_label = store
                        .sessions
                        .iter()
                        .find(|s| s.session_id == req.session_id)
                        .map(|s| s.label.clone())
                        .unwrap_or_default();
                    let sess_blocks: Vec<&BlockEntity> = store
                        .blocks
                        .iter()
                        .filter(|b| b.session_id == req.session_id)
                        .collect();
                    let block_count = sess_blocks.len();
                    let mut active_agents = Vec::new();
                    let mut affected_blocks = Vec::new();
                    for b in &sess_blocks {
                        if affected_blocks.len() < 16 {
                            affected_blocks.push(format!("{} ({})", b.label, b.block_id.0));
                        }
                        if let Some(pty_blk) = st.pty.get_block(b.block_id.as_str()) {
                            if let Some(ag) = pty_blk.agent.as_ref() {
                                if !ag.provider.is_empty() && ag.provider != "shell" {
                                    active_agents.push(format!(
                                        "{}:{}",
                                        ag.provider,
                                        if !ag.title.is_empty() {
                                            ag.title.as_str()
                                        } else {
                                            b.label.as_str()
                                        }
                                    ));
                                }
                            }
                        }
                    }
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    tracing::warn!(
                        session_id = %req.session_id.0,
                        label = %target_label,
                        block_count,
                        active_agent_count = active_agents.len(),
                        undoable = ?req.undoable,
                        allow_undo,
                        ws_client_id = ?ws_cid,
                        principal = ?auth.principal,
                        guard_enabled,
                        "audit session.destroy dispatch"
                    );
                    let needs_confirm = guard_enabled
                        && ((target_label == "default" && block_count > 0)
                            || block_count > 1
                            || !active_agents.is_empty());
                    if needs_confirm {
                        let confirmed = origin.confirm_token().is_some_and(|tok| {
                            st.runtime.consume_confirmation(
                                tok,
                                &auth.identity,
                                "session.destroy",
                                req.session_id.as_str(),
                            )
                        });
                        if !confirmed {
                            let summary = format!(
                                "Destroying session {target_label:?} ({}) will terminate {block_count} block(s){}",
                                req.session_id.0,
                                if active_agents.is_empty() {
                                    String::new()
                                } else {
                                    format!(" including {} active agent(s)", active_agents.len())
                                }
                            );
                            let challenge = st.runtime.issue_confirmation(
                                &auth.identity,
                                "session.destroy",
                                req.session_id.as_str(),
                                target_label.clone(),
                                block_count,
                                active_agents,
                                affected_blocks,
                                summary.clone(),
                            );
                            tracing::warn!(
                                session_id = %req.session_id.0,
                                block_count,
                                token = %challenge.token,
                                ws_client_id = ?ws_cid,
                                principal = ?auth.principal,
                                "BLOCKED session.destroy pending 2FA confirmation"
                            );
                            return Err(RpcError::confirmation_required(
                                format!("confirmation required: {summary}"),
                                challenge,
                            ));
                        }
                    }
                    let (op, held) = op_session_destroy(store, &req.session_id, allow_undo)?;
                    Ok((req.session_id, op, held))
                },
                |_store, (sid, op, held)| {
                    st.event_bus.detach_all_from_session(sid);
                    if let Some(h) = held.clone() {
                        if let Some(cid) = origin.ws_client_id() {
                            let extra_kills =
                                st.runtime.release_holds_for_destroyed_session(sid, Some(cid));
                            kill_after.extend(extra_kills);
                            st.runtime.push_undo(cid, UndoItem::Session(h));
                        }
                    } else {
                        let extra_kills =
                            st.runtime.release_holds_for_destroyed_session(sid, None);
                        kill_after.extend(extra_kills);
                        st.runtime.forget_blocks(&op.kill_blocks);
                        kill_after.extend(op.kill_blocks.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, Ok(json!({})));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.map(|_| json!({}));
        }

        "session.move" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Unrevisioned,
                    |store| {
                        let req: SessionMoveRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_session_move(store, &req)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, Ok(json!({})));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .map(|_| json!({}));
        }

        "session.set_label" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: SessionSetLabelRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_session_set_label(store, &req)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.close_window" => {
            let guard_enabled = std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: CloseWindowRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    if guard_enabled {
                        if let Some(sess) = store.sessions.iter().find(|s| s.session_id == req.session_id) {
                            let target_wid = req.window_id.as_ref().or(sess.active_window_id.as_ref());
                            if let Some(win) = target_wid
                                .and_then(|wid| sess.windows.iter().find(|w| &w.window_id == wid))
                            {
                                let bids = win.block_ids();
                                let mut active_agents = Vec::new();
                                let mut affected_blocks = Vec::new();
                                for bid in &bids {
                                    if let Some(b) = store.block(bid) {
                                        if affected_blocks.len() < 16 {
                                            affected_blocks.push(format!("{} ({})", b.label, b.block_id.0));
                                        }
                                        if let Some(pty_blk) = st.pty.get_block(b.block_id.as_str()) {
                                            if let Some(ag) = pty_blk.agent.as_ref() {
                                                if !ag.provider.is_empty() && ag.provider != "shell" {
                                                    active_agents.push(format!("{}:{}", ag.provider, b.label));
                                                }
                                            }
                                        }
                                    }
                                }
                                // Do not let WS `undoable: true` bypass 2FA for multi-block or active-agent windows.
                                if bids.len() > 1 || !active_agents.is_empty() {
                                    let confirmed = origin.confirm_token().is_some_and(|tok| {
                                        st.runtime.consume_confirmation(
                                            tok,
                                            &auth.identity,
                                            "session.close_window",
                                            win.window_id.as_str(),
                                        )
                                    });
                                    if !confirmed {
                                        let summary = format!(
                                            "Closing window {:?} ({}) will terminate {} block(s){}",
                                            win.label,
                                            win.window_id.0,
                                            bids.len(),
                                            if active_agents.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" including {} active agent(s)", active_agents.len())
                                            }
                                        );
                                        let challenge = st.runtime.issue_confirmation(
                                            &auth.identity,
                                            "session.close_window",
                                            win.window_id.as_str(),
                                            win.label.clone(),
                                            bids.len(),
                                            active_agents,
                                            affected_blocks,
                                            summary.clone(),
                                        );
                                        return Err(RpcError::confirmation_required(
                                            format!("confirmation required: {summary}"),
                                            challenge,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    op_close_window(store, &req, allow_undo)
                },
                |_store, (op, held)| {
                    if let Some(h) = held.clone() {
                        if let Some(cid) = origin.ws_client_id() {
                            let bids: Vec<BlockId> = h.blocks.iter().map(|b| b.block_id.clone()).collect();
                            st.runtime.forget_blocks(&bids);
                            st.runtime.push_undo(cid, UndoItem::Window(h));
                        }
                    } else {
                        st.runtime.forget_blocks(&op.kill_blocks);
                        kill_after.extend(op.kill_blocks.clone());
                    }
                    if let Some(ref place) = op.focus_push {
                        st.runtime.push_focus(&auth.identity, place.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, to_json(op.value));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.and_then(|(op, _)| to_json(op.value));
        }

        "session.focus_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: FocusWindowRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_window(store, &req)
            });
        }
        "session.focus_next_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_window(store, &req, true)
            });
        }
        "session.focus_previous_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_window(store, &req, false)
            });
        }
        "session.move_window" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: MoveWindowRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_move_window(store, &req)
            });
        }
        "session.set_window_label" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: SetWindowLabelRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_set_window_label(store, &req)
            });
        }
        "session.transfer_window" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::SyncRevision,
                    |store| {
                        let req: TransferWindowRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.to_session_id))?;
                        op_transfer_window(store, &st.limits, &req)
                    },
                    |_store, (op, moved_blocks)| {
                        st.runtime.forget_blocks(moved_blocks);
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|(op, _)| to_json(op.value));
        }

        "session.detach_block" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::SyncRevision,
                    |store| {
                        let req: BlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_detach_block(store, &req.session_id, &req.block_id)
                    },
                    |_store, op| {
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.move_block" => {
            // Check whether block is detached so detached->placed gets SyncRevision.
            let was_detached = st.model_store.read_locked(|store| {
                payload
                    .and_then(|v| serde_json::from_value::<MoveBlockRequest>(v.clone()).ok())
                    .and_then(|req| {
                        store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == req.session_id)
                            .map(|s| s.detached_block_ids.contains(&req.block_id))
                    })
                    .unwrap_or(false)
            });
            let change = if was_detached {
                StoreChange::SyncRevision
            } else {
                StoreChange::Revision
            };
            return st
                .model_store
                .mutate_and_commit(
                    change,
                    |store| {
                        let req: MoveBlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        let (op, _) = op_move_block(store, &st.limits, &req)?;
                        Ok(op)
                    },
                    |_store, op| {
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(&op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.swap_blocks" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: SwapBlocksRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_swap_blocks(store, &req)
            });
        }
        "session.resize_pane" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: ResizePaneRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_resize_pane(store, &req)
            });
        }
        "session.zoom_block" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: ZoomBlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_zoom_block(store, &req)
                    },
                    |_store, op| {
                        if let Some(ref place) = op.focus_push {
                            st.runtime.push_focus(&auth.identity, place.clone());
                        }
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(&op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.set_block_label" => {
            let is_detached_hint = st.model_store.read_locked(|store| {
                payload
                    .and_then(|v| serde_json::from_value::<SetBlockLabelRequest>(v.clone()).ok())
                    .and_then(|req| {
                        store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == req.session_id)
                            .map(|s| s.detached_block_ids.contains(&req.block_id))
                    })
                    .unwrap_or(false)
            });
            let change = if is_detached_hint {
                StoreChange::Unrevisioned
            } else {
                StoreChange::Revision
            };
            return st
                .model_store
                .mutate_and_commit(
                    change,
                    |store| {
                        let req: SetBlockLabelRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        let (op, _) = op_set_block_label(store, &req)?;
                        Ok(op)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.set_block_config" => {
            let is_detached_hint = st.model_store.read_locked(|store| {
                payload
                    .and_then(|v| serde_json::from_value::<SetBlockConfigRequest>(v.clone()).ok())
                    .and_then(|req| {
                        store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == req.session_id)
                            .map(|s| s.detached_block_ids.contains(&req.block_id))
                    })
                    .unwrap_or(false)
            });
            let change = if is_detached_hint {
                StoreChange::Unrevisioned
            } else {
                StoreChange::SyncRevision
            };
            return st
                .model_store
                .mutate_and_commit(
                    change,
                    |store| {
                        let req: SetBlockConfigRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        let (op, _) = op_set_block_config(store, &req)?;
                        Ok(op)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.focus_block" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: BlockRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_block(store, &req.session_id, &req.block_id)
            });
        }
        "session.focus_next_pane" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_pane(store, &req, true)
            });
        }
        "session.focus_previous_pane" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: WrapRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_step_pane(store, &req, false)
            });
        }
        "session.focus_direction" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: FocusDirectionRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_focus_direction(store, &req)
            });
        }

        "focus_history.reverse" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: FocusHistoryReverseRequest = parse_payload(payload)?;
                        check_session_and_attach(
                            st,
                            store,
                            origin,
                            name,
                            spec.attach,
                            req.session_id.as_ref(),
                        )?;
                        let current_sid = req.session_id.clone().or_else(|| {
                            st.runtime
                                .current_focus_place(&auth.identity)
                                .map(|p| p.session_id)
                        });
                        let current_block = current_sid.as_ref().and_then(|sid| {
                            let s = store.sessions.iter().find(|s| &s.session_id == sid)?;
                            let aid = s.active_window_id.as_ref()?;
                            let w = s.windows.iter().find(|w| &w.window_id == aid)?;
                            w.focused_block_id.clone()
                        });
                        let entry = st.runtime.reverse_focus(
                            &auth.identity,
                            &req,
                            current_block.as_ref(),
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
                        );
                        let Some(entry) = entry else {
                            return Ok((
                                FocusHistoryReverseResponse {
                                    reversed: false,
                                    ..Default::default()
                                },
                                Vec::new(),
                            ));
                        };
                        let op = op_focus_block(store, &entry.place.session_id, &entry.place.block_id)?;
                        Ok((
                            FocusHistoryReverseResponse {
                                reversed: true,
                                block_id: Some(entry.place.block_id),
                                window_id: Some(entry.place.window_id),
                                session_id: Some(entry.place.session_id),
                                cursor: Some(entry.seq),
                            },
                            op.events,
                        ))
                    },
                    |_store, (resp, events)| {
                        // `focus_history.reverse` moves focus WITHOUT pushing to FocusHistory!
                        st.event_bus.publish_batch(events.clone());
                        origin.send_ws_response(st, to_json(resp));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|(resp, _)| to_json(resp));
        }

        "session.float_block" => {
            return st
                .model_store
                .mutate_and_commit(
                    StoreChange::Revision,
                    |store| {
                        let req: FloatBlockRequest = parse_payload(payload)?;
                        check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                        op_float_block(store, &req)
                    },
                    |_store, op| {
                        st.event_bus.publish_batch(op.events.clone());
                        origin.send_ws_response(st, to_json(&op.value));
                    },
                    |err| origin.send_ws_response(st, Err(err.clone())),
                )
                .and_then(|op| to_json(op.value));
        }

        "session.close_layer" => {
            let mut kill_after = Vec::new();
            let guard_enabled = !matches!(
                std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                    .ok()
                    .as_deref()
                    .map(str::trim),
                Some("0" | "false" | "FALSE" | "no" | "NO")
            );
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: LayerRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    if guard_enabled {
                        if let Some(sess) = store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == req.session_id)
                        {
                            if let Some(layer) = sess
                                .windows
                                .iter()
                                .flat_map(|w| w.layers.iter())
                                .find(|l| l.layer_id == req.layer_id && l.kind != kore_proto::object_model::LayerKind::Tiled)
                            {
                                let bids = layer
                                    .root
                                    .as_ref()
                                    .map(|r| r.block_ids())
                                    .unwrap_or_default();
                                let mut active_agents = Vec::new();
                                let mut affected_blocks = Vec::new();
                                for bid in &bids {
                                    if let Some(b) = store.block(bid) {
                                        if affected_blocks.len() < 16 {
                                            affected_blocks.push(format!("{} ({})", b.label, b.block_id.0));
                                        }
                                        if let Some(pty_blk) = st.pty.get_block(b.block_id.as_str()) {
                                            if let Some(ag) = pty_blk.agent.as_ref() {
                                                if !ag.provider.is_empty() && ag.provider != "shell" {
                                                    active_agents.push(format!("{}:{}", ag.provider, b.label));
                                                }
                                            }
                                        }
                                    }
                                }
                                if bids.len() > 1 || !active_agents.is_empty() {
                                    let confirmed = origin.confirm_token().is_some_and(|tok| {
                                        st.runtime.consume_confirmation(
                                            tok,
                                            &auth.identity,
                                            "session.close_layer",
                                            layer.layer_id.as_str(),
                                        )
                                    });
                                    if !confirmed {
                                        let summary = format!(
                                            "Closing floating layer {} will terminate {} block(s){}",
                                            layer.layer_id.0,
                                            bids.len(),
                                            if active_agents.is_empty() {
                                                String::new()
                                            } else {
                                                format!(" including {} active agent(s)", active_agents.len())
                                            }
                                        );
                                        let challenge = st.runtime.issue_confirmation(
                                            &auth.identity,
                                            "session.close_layer",
                                            layer.layer_id.as_str(),
                                            layer.layer_id.0.clone(),
                                            bids.len(),
                                            active_agents,
                                            affected_blocks,
                                            summary.clone(),
                                        );
                                        return Err(RpcError::confirmation_required(
                                            format!("confirmation required: {summary}"),
                                            challenge,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    op_close_layer(store, &req)
                },
                |_store, op| {
                    st.runtime.forget_blocks(&op.kill_blocks);
                    kill_after.extend(op.kill_blocks.clone());
                    if let Some(ref place) = op.focus_push {
                        st.runtime.push_focus(&auth.identity, place.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, to_json(op.value));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.and_then(|op| to_json(op.value));
        }

        "session.raise_layer" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: RestackLayerRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_restack_layer(store, &req, true)
            });
        }
        "session.lower_layer" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: RestackLayerRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_restack_layer(store, &req, false)
            });
        }
        "session.resize_layer" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: ResizeLayerRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_resize_layer(store, &req)
            });
        }
        "session.set_layer_state" => {
            return run_revision_op(st, auth, origin, |store| {
                let req: SetLayerStateRequest = parse_payload(payload)?;
                check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                op_set_layer_state(store, &req)
            });
        }

        "block.close" => {
            let guard_enabled = std::env::var("KORE_PROTECT_DEFAULT_SESSION")
                .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
                .unwrap_or(true);
            let mut kill_after = Vec::new();
            let res = st.model_store.mutate_and_commit(
                StoreChange::SyncRevision,
                |store| {
                    let req: BlockCloseRequest = parse_payload(payload)?;
                    check_session_and_attach(st, store, origin, name, spec.attach, Some(&req.session_id))?;
                    let allow_undo = req.undoable.unwrap_or(false)
                        && is_ws_attached_to_session(st, origin, &req.session_id);
                    // Do not let WS `undoable: true` bypass 2FA when targeting an active agent.
                    if guard_enabled {
                        let resolved_bid = req.block_id.clone().or_else(|| {
                            let wid = req.window_id.as_ref()?;
                            store
                                .sessions
                                .iter()
                                .find(|s| s.session_id == req.session_id)?
                                .windows
                                .iter()
                                .find(|w| &w.window_id == wid)?
                                .focused_block_id
                                .clone()
                        });
                        if let Some(ref bid) = resolved_bid {
                            if let Some(pty_blk) = st.pty.get_block(bid.as_str()) {
                                if !pty_blk.ephemeral {
                                    if let Some(ag) = pty_blk.agent.as_ref() {
                                        if !ag.provider.is_empty() && ag.provider != "shell" {
                                            let confirmed = origin.confirm_token().is_some_and(|tok| {
                                                st.runtime.consume_confirmation(
                                                    tok,
                                                    &auth.identity,
                                                    "block.close",
                                                    bid.as_str(),
                                                )
                                            });
                                            if !confirmed {
                                                let lbl = store
                                                    .block(bid)
                                                    .map(|b| b.label.clone())
                                                    .unwrap_or_else(|| bid.0.clone());
                                                let agent_desc = format!(
                                                    "{}:{}",
                                                    ag.provider,
                                                    if !ag.title.is_empty() {
                                                        ag.title.as_str()
                                                    } else {
                                                        lbl.as_str()
                                                    }
                                                );
                                                let summary = format!(
                                                    "Closing block {lbl:?} ({}) will terminate active agent {agent_desc}",
                                                    bid.0
                                                );
                                                let challenge = st.runtime.issue_confirmation(
                                                    &auth.identity,
                                                    "block.close",
                                                    bid.as_str(),
                                                    lbl.clone(),
                                                    1,
                                                    vec![agent_desc],
                                                    vec![format!("{lbl} ({})", bid.0)],
                                                    summary.clone(),
                                                );
                                                return Err(RpcError::confirmation_required(
                                                    format!("confirmation required: {summary}"),
                                                    challenge,
                                                ));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    op_block_close(store, &req, allow_undo)
                },
                |_store, (op, held, _was_detached)| {
                    if let Some(h) = held.clone() {
                        if let Some(cid) = origin.ws_client_id() {
                            st.runtime.forget_blocks(std::slice::from_ref(&h.block.block_id));
                            st.runtime.push_undo(cid, UndoItem::Block(h));
                        }
                    } else {
                        st.runtime.forget_blocks(&op.kill_blocks);
                        kill_after.extend(op.kill_blocks.clone());
                    }
                    if let Some(ref place) = op.focus_push {
                        st.runtime.push_focus(&auth.identity, place.clone());
                    }
                    st.event_bus.publish_batch(op.events.clone());
                    origin.send_ws_response(st, to_json(&op.value));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            );
            cleanup_killed_ptys(st, &kill_after);
            return res.and_then(|(op, _, _)| to_json(op.value));
        }

        "client.undo_close" => {
            return handle_undo_close(st, auth, origin, payload);
        }

        _ => return Err(unhandled_control_method(name)),
    }
}

// -----------------------------------------------------------------------
// C. Read-only / Runtime-only / Hosts / Server methods (under `read_locked`)
// -----------------------------------------------------------------------
async fn dispatch_readonly_method(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let mut kill_after = Vec::new();
    let foreign_count = st.model_store.foreign_blocks().len() as u64;
    let res = st.model_store.read_locked(|store| {
        let out = dispatch_readonly_or_runtime(
            st,
            store,
            foreign_count,
            auth,
            origin,
            spec,
            payload,
            &mut kill_after,
        );
        origin.send_ws_response(st, out.clone());
        out
    });
    cleanup_killed_ptys(st, &kill_after);
    res
}
