use std::collections::BTreeMap;
use axum::body::Bytes;
use kore_proto::model::{mode_bits, BlockStatus, PaneSize};
use kore_proto::object_model::{canonical_terminal_name, is_terminal_block, parse_payload, Access,
    Attach, BlockId, BlockMethodRequest, CallerKind, Empty, ErrorCode, LocalPty, MethodSpec,
    NamedBlockMethodRequest, RpcError, SessionId, SetBlockLabelRequest, SizeChangedPayload,
    StoreChange, TerminalBlobReadArgs, TerminalCaptureArgs, TerminalFormatArgs,
    TerminalFormatResult, TerminalProcessResult, TerminalPwdResult, TerminalRenameArgs,
    TerminalResizeArgs, TerminalSendKeyArgs, TerminalSetEphemeralArgs, TerminalSizeResult,
    TerminalTitleResult, TerminalWakeResult, TerminalWriteArgs, TerminalWriteResult,
    FORMAT_MAX_BYTES, MAX_MESSAGE_BYTES, SHARE_TERMINAL_METHODS, TERMINAL_CREATOR,
    TERMINAL_METHODS};
use kore_proto::rfc3339_from_unix;
use serde_json::{json, Value};
use crate::api::schema::{TUNNEL_CREATOR, TUNNEL_LISTEN_FLAVOR};
use crate::auth::AuthContext;
use crate::data_stream::{DataTicketKind, DATA_SUBPROTOCOL_BYTES_V1};
use crate::event_bus::rfc3339_now;
use crate::object_ops::op_set_block_label;
use crate::server::DaemonState;
use super::remote::{forward_rpc_to_peer, resolve_remote_route_for_block};
use super::{RpcOrigin, check_session_and_attach, check_share_scope_fields, to_json};

fn encode_named_key(key: &str) -> Result<Vec<u8>, RpcError> {
    if key.is_empty() {
        return Err(RpcError::new(ErrorCode::BadRequest, "empty key name"));
    }
    if let Some(rest) = key.strip_prefix("C-").or_else(|| key.strip_prefix("Ctrl-")) {
        let mut chars = rest.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            let b = match ch {
                'a'..='z' => (ch as u8) - b'a' + 1,
                'A'..='Z' => (ch as u8) - b'A' + 1,
                '@' | ' ' => 0x00,
                '[' => 0x1b,
                '\\' => 0x1c,
                ']' => 0x1d,
                '^' => 0x1e,
                '_' => 0x1f,
                '?' => 0x7f,
                _ => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("unsupported control key {key:?}"),
                    ));
                }
            };
            return Ok(vec![b]);
        }
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("invalid control key {key:?}"),
        ));
    }
    if let Some(rest) = key.strip_prefix("M-").or_else(|| key.strip_prefix("Alt-")) {
        if rest.len() == 1 && rest.is_ascii() {
            return Ok(vec![0x1b, rest.as_bytes()[0]]);
        }
        return Err(RpcError::new(
            ErrorCode::BadRequest,
            format!("invalid meta key {key:?}"),
        ));
    }
    let bytes = match key {
        "Enter" | "Return" | "CR" => b"\r".to_vec(),
        "Tab" => b"\t".to_vec(),
        "BTab" | "S-Tab" => b"\x1b[Z".to_vec(),
        "Esc" | "Escape" => b"\x1b".to_vec(),
        "BSpace" | "Backspace" => b"\x7f".to_vec(),
        "Space" => b" ".to_vec(),
        "Up" | "ArrowUp" => b"\x1b[A".to_vec(),
        "Down" | "ArrowDown" => b"\x1b[B".to_vec(),
        "Right" | "ArrowRight" => b"\x1b[C".to_vec(),
        "Left" | "ArrowLeft" => b"\x1b[D".to_vec(),
        "Home" => b"\x1b[H".to_vec(),
        "End" => b"\x1b[F".to_vec(),
        "PgUp" | "PageUp" | "PPage" => b"\x1b[5~".to_vec(),
        "PgDn" | "PageDown" | "NPage" => b"\x1b[6~".to_vec(),
        "Delete" | "Del" | "DC" => b"\x1b[3~".to_vec(),
        "Insert" | "IC" => b"\x1b[2~".to_vec(),
        other if other.chars().count() == 1 => other.as_bytes().to_vec(),
        other => {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!("unknown key name {other:?}"),
            ));
        }
    };
    Ok(bytes)
}

fn format_extras_bitmask(args: &TerminalFormatArgs) -> u32 {
    let mut bits = 0u32;
    if args.extra_palette.unwrap_or(false) { bits |= 1 << 0; }
    if args.extra_modes.unwrap_or(false) { bits |= 1 << 1; }
    if args.extra_scrolling_region.unwrap_or(false) { bits |= 1 << 2; }
    if args.extra_tabstops.unwrap_or(false) { bits |= 1 << 3; }
    if args.extra_pwd.unwrap_or(false) { bits |= 1 << 4; }
    if args.extra_keyboard.unwrap_or(false) { bits |= 1 << 5; }
    if args.extra_cursor.unwrap_or(false) { bits |= 1 << 6; }
    if args.extra_style.unwrap_or(false) { bits |= 1 << 7; }
    if args.extra_hyperlink.unwrap_or(false) { bits |= 1 << 8; }
    if args.extra_protection.unwrap_or(false) { bits |= 1 << 9; }
    if args.extra_kitty_keyboard.unwrap_or(false) { bits |= 1 << 10; }
    if args.extra_charsets.unwrap_or(false) { bits |= 1 << 11; }
    bits
}

fn slice_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn finalize_format_result(
    st: &DaemonState,
    content: String,
    max_bytes: Option<u64>,
) -> Result<TerminalFormatResult, RpcError> {
    let total = content.len() as u64;
    match max_bytes {
        Some(mb) if mb > 0 => {
            let cap = mb.min(FORMAT_MAX_BYTES) as usize;
            if content.len() <= cap {
                Ok(TerminalFormatResult {
                    content,
                    eof: Some(true),
                    id: None,
                    total: (total > 0).then_some(total),
                })
            } else {
                let first = slice_utf8_prefix(&content, cap).to_string();
                let id = st
                    .format_blobs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(content);
                Ok(TerminalFormatResult {
                    content: first,
                    eof: Some(false),
                    id: Some(id),
                    total: Some(total),
                })
            }
        }
        _ => {
            if content.len() > MAX_MESSAGE_BYTES {
                return Err(RpcError::new(
                    ErrorCode::TooLarge,
                    format!(
                        "formatted terminal output ({} bytes) exceeds max message size ({MAX_MESSAGE_BYTES}); pass max_bytes",
                        content.len()
                    ),
                ));
            }
            Ok(TerminalFormatResult {
                content,
                eof: None,
                id: None,
                total: None,
            })
        }
    }
}

pub(super) async fn handle_named_terminal_rpc(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    raw_method: &str,
    method_name: &'static str,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    if !kore_proto::object_model::Access::Share.allows(auth.caller) {
        let err = RpcError::new(ErrorCode::Refused, "caller not permitted");
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }
    if auth.caller == CallerKind::Share && !SHARE_TERMINAL_METHODS.contains(&method_name) {
        let err = RpcError::new(
            ErrorCode::Refused,
            format!("share link may not call {TERMINAL_CREATOR}.{method_name}"),
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }
    let req: NamedBlockMethodRequest = match parse_payload(payload) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    handle_terminal_method(
        st,
        auth,
        origin,
        raw_method,
        method_name,
        req.session_id,
        req.block_id,
        req.args,
        req.client_seq,
    )
    .await
}

pub(super) async fn handle_block_method_rpc(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let req: BlockMethodRequest = match parse_payload(payload) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if let Err(e) = check_share_scope_fields(auth, Some(&req.session_id), Some(&req.block_id)) {
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
        return Err(e);
    }
    let canon = canonical_terminal_name(&req.method);
    let m_short = canon.rsplit_once('.').map_or(canon.as_ref(), |(_, m)| m);

    // Handle `com.superlogical.tunnel` block methods (e.g. `info`).
    let tunnel_blk = st.model_store.read_locked(|store| {
        store
            .block(&req.block_id)
            .filter(|b| b.session_id == req.session_id && b.creator_name == TUNNEL_CREATOR)
            .cloned()
    });
    if let Some(blk) = tunnel_blk {
        let out = if m_short == "info" {
            let opts = blk.options.unwrap_or_else(|| json!({}));
            let mode = if blk.flavor == TUNNEL_LISTEN_FLAVOR {
                "listen"
            } else {
                "dial"
            };
            let (listen, conns) = if let Some((l, c)) = st
                .data_tickets
                .tunnel_listener_info(blk.block_id.as_str())
            {
                (l, c)
            } else {
                (
                    opts.get("listen")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    st.data_tickets.block_conn_count(blk.block_id.as_str()),
                )
            };
            let connect = opts
                .get("connect")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let direction = opts
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or(if mode == "listen" { "remote" } else { "local" })
                .to_string();
            Ok(json!({
                "mode": mode,
                "direction": direction,
                "listen": listen,
                "connect": connect,
                "connections": conns,
                "active": true,
            }))
        } else {
            Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown tunnel block method {:?}", req.method),
            ))
        };
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, out.clone()));
        return out;
    }

    if auth.caller == CallerKind::Share && !SHARE_TERMINAL_METHODS.contains(&m_short) {
        let err = RpcError::new(
            ErrorCode::Refused,
            format!("share link may not call block method {:?}", req.method),
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }
    let Some(&method_name) = TERMINAL_METHODS.iter().find(|&&tm| tm == m_short) else {
        let err = RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown block method {:?}", req.method),
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    };
    handle_terminal_method(
        st,
        auth,
        origin,
        spec.name,
        method_name,
        req.session_id,
        req.block_id,
        req.args,
        req.client_seq,
    )
    .await
}

/// Validate a terminal file-operation path (`list_dir`, `download_begin`, `upload_begin`)
/// against the same canonical workspace sandbox as `/api/v2/fs/*` (`fs_api`), plus explicit
/// protection of daemon credentials/sockets inside `<runtime_dir>`.
fn validate_terminal_fs_path(
    st: &DaemonState,
    auth: &AuthContext,
    block_cwd: &str,
    candidate: &std::path::Path,
    must_exist: bool,
) -> Result<std::path::PathBuf, RpcError> {
    let cwds: Vec<String> = if block_cwd.trim().is_empty() {
        Vec::new()
    } else {
        vec![block_cwd.to_string()]
    };
    let roots = crate::fs_api::collect_roots(&cwds, false);
    let candidate_str = candidate.to_string_lossy();
    let is_owner = Access::Owner.allows(auth.caller);
    crate::fs_api::resolve_safe_path_guarded(
        &candidate_str,
        &roots,
        &st.runtime_dir,
        is_owner,
        must_exist,
        false,
    )
    .map_err(|e| {
        let msg = e.to_string();
        if msg.contains("No such file") || msg.contains("not found") {
            RpcError::new(ErrorCode::NotFound, format!("path not found: {candidate_str}"))
        } else {
            RpcError::new(ErrorCode::Refused, msg)
        }
    })
}

/// Unified M4 `kore.terminal.*` / `com.superlogical.terminal.*` / `block.method` dispatcher.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_terminal_method(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    raw_method: &str,
    method_name: &'static str,
    session_id: SessionId,
    block_id: BlockId,
    args: Option<Value>,
    client_seq: Option<u64>,
) -> Result<Value, RpcError> {
    if client_seq.is_some() && !matches!(method_name, "write" | "send_key") {
        let err = RpcError::new(
            ErrorCode::BadRequest,
            "client_seq is only supported on kore.terminal.write and kore.terminal.send_key",
        );
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }

    let pre = st.model_store.read_locked(|store| {
        check_share_scope_fields(auth, Some(&session_id), Some(&block_id))?;
        check_session_and_attach(st, store, origin, raw_method, Attach::Any, Some(&session_id))?;
        let Some(blk) = store
            .block(&block_id)
            .filter(|b| b.session_id == session_id)
        else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("no block {block_id} in session {session_id}"),
            ));
        };
        if !is_terminal_block(&blk.creator_name, &blk.flavor) {
            if method_name == "resize" {
                return Ok((true, blk.clone()));
            }
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!(
                    "block {block_id} (flavor {:?}) is not a terminal block",
                    blk.flavor
                ),
            ));
        }
        Ok((store.is_local(blk), blk.clone()))
    });

    let (is_local, blk_entity) = match pre {
        Ok(v) => v,
        Err(e) => {
            if method_name == "process" && e.code == ErrorCode::NotFound {
                if let Some(code) = st.runtime.get_recent_exit(&block_id) {
                    let ok = to_json(TerminalProcessResult {
                        foreground: None,
                        child: None,
                        ancestors: Vec::new(),
                        home: std::env::var("HOME").ok(),
                        last_exit: Some(kore_proto::object_model::LastExit {
                            exit_code: code,
                            error: None,
                        }),
                    });
                    st.model_store
                        .read_locked(|_| origin.send_ws_response(st, ok.clone()));
                    return ok;
                }
            }
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if !is_terminal_block(&blk_entity.creator_name, &blk_entity.flavor) && method_name == "resize" {
        let ok = Ok(json!({}));
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, ok.clone()));
        return ok;
    }
    let last_exit = blk_entity.last_exit.clone();

    if !is_local {
        let outcome = if let Some(route) = resolve_remote_route_for_block(st, &blk_entity) {
            let mut fwd = json!({
                "session_id": route.peer_session_id,
                "block_id": route.peer_block_id,
            });
            if let Some(a) = args {
                fwd["args"] = a;
            }
            if let Some(cs) = client_seq {
                fwd["client_seq"] = json!(cs);
            }
            let target_method = format!("{TERMINAL_CREATOR}.{method_name}");
            forward_rpc_to_peer(st, &route.peer_base_url, &route.peer_token, &target_method, &fwd).await
        } else {
            Err(RpcError::new(
                ErrorCode::HostUnreachable,
                "remote block host unreachable",
            ))
        };
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
        return outcome;
    }

    // Store-mutating terminal methods (`set_ephemeral`, `rename`) emit their WS
    // response atomically inside `mutate_and_commit` (Ordering Rule 2).
    if method_name == "set_ephemeral" {
        let parsed: TerminalSetEphemeralArgs = match parse_payload(args.as_ref()) {
            Ok(v) => v,
            Err(e) => {
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        };
        if let Err(e) = st.pty.set_ephemeral(block_id.as_str(), parsed.ephemeral) {
            let err = RpcError::new(ErrorCode::NotFound, e.to_string());
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
            return Err(err);
        }
        return st
            .model_store
            .mutate_and_commit(
                StoreChange::Unrevisioned,
                |store| {
                    let Some(blk) = store
                        .blocks
                        .iter_mut()
                        .find(|b| b.block_id == block_id && b.session_id == session_id)
                    else {
                        return Err(RpcError::new(
                            ErrorCode::NotFound,
                            format!("no block {block_id} in session {session_id}"),
                        ));
                    };
                    let mut map = blk
                        .options
                        .take()
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default();
                    if parsed.ephemeral {
                        map.insert("ephemeral".into(), json!(true));
                    } else {
                        map.remove("ephemeral");
                    }
                    blk.options = (!map.is_empty()).then_some(Value::Object(map));
                    Ok(())
                },
                |_store, _| {
                    origin.send_ws_response(st, Ok(json!({})));
                },
                |err| origin.send_ws_response(st, Err(err.clone())),
            )
            .map(|_| json!({}));
    }

    if method_name == "rename" {
        let parsed: TerminalRenameArgs = match parse_payload(args.as_ref()) {
            Ok(v) => v,
            Err(e) => {
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                return Err(e);
            }
        };
        let is_detached_hint = st.model_store.read_locked(|store| {
            store
                .sessions
                .iter()
                .find(|s| s.session_id == session_id)
                .is_some_and(|s| s.detached_block_ids.contains(&block_id))
        });
        let change = if is_detached_hint {
            StoreChange::Unrevisioned
        } else {
            StoreChange::Revision
        };
        let res = st.model_store.mutate_and_commit(
            change,
            |store| {
                let (op, _is_detached) = op_set_block_label(
                    store,
                    &SetBlockLabelRequest {
                        session_id: session_id.clone(),
                        block_id: block_id.clone(),
                        label: Some(parsed.label.clone()),
                    },
                )?;
                let new_label = store
                    .block(&block_id)
                    .map(|b| b.label.clone())
                    .unwrap_or_default();
                Ok((op, new_label))
            },
            |_store, (op, new_label)| {
                let _ = st
                    .pty
                    .set_block_title(block_id.as_str(), new_label.clone(), "rename".into());
                st.event_bus.publish_batch(op.events.clone());
                let resp = json!({
                    "block_id": block_id,
                    "label": new_label,
                    "revision": op.value.revision,
                });
                origin.send_ws_response(st, Ok(resp));
            },
            |err| origin.send_ws_response(st, Err(err.clone())),
        );
        if let Ok((op, new_label)) = res {
            if let Ok(ev_payload) = serde_json::to_value(TerminalTitleResult {
                title: new_label.clone(),
                owner: None,
            }) {
                st.publish_terminal_block_event(block_id.as_str(), "title_changed", ev_payload);
            }
            return Ok(json!({
                "block_id": block_id,
                "label": new_label,
                "revision": op.value.revision,
            }));
        }
        return res.map(|_| json!({}));
    }

    let is_exited = last_exit.is_some();
    let outcome: Result<Value, RpcError> = match method_name {
        "write" => match parse_payload::<TerminalWriteArgs>(args.as_ref()) {
            Ok(parsed) => {
                write_terminal_bytes_deduped(
                    st,
                    origin,
                    &block_id,
                    is_exited,
                    parsed.data.into_bytes(),
                    client_seq,
                )
                .await
            }
            Err(e) => Err(e),
        },
        "send_key" => match parse_payload::<TerminalSendKeyArgs>(args.as_ref()) {
            Ok(parsed) => {
                let mut key_list = Vec::new();
                if let Some(k) = parsed.key {
                    key_list.push(k);
                }
                key_list.extend(parsed.keys);
                if key_list.is_empty() {
                    Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "send_key requires key or non-empty keys",
                    ))
                } else {
                    let mut bytes = Vec::new();
                    let mut encode_err = None;
                    for k in &key_list {
                        match encode_named_key(k) {
                            Ok(b) => bytes.extend_from_slice(&b),
                            Err(e) => {
                                encode_err = Some(e);
                                break;
                            }
                        }
                    }
                    if let Some(e) = encode_err {
                        Err(e)
                    } else {
                        write_terminal_bytes_deduped(
                            st,
                            origin,
                            &block_id,
                            is_exited,
                            bytes,
                            client_seq,
                        )
                        .await
                    }
                }
            }
            Err(e) => Err(e),
        },
        "resize" => (|| {
            let parsed: TerminalResizeArgs = parse_payload(args.as_ref())?;
            if parsed.columns == 0 || parsed.rows == 0 {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "columns and rows must be > 0",
                ));
            }
            let cols = u16::try_from(parsed.columns).unwrap_or(u16::MAX);
            let rows = u16::try_from(parsed.rows).unwrap_or(u16::MAX);
            let cell_w = parsed.cell_width_px.unwrap_or(0);
            let cell_h = parsed.cell_height_px.unwrap_or(0);
            let pixel_w = u16::try_from(u32::from(cols).saturating_mul(cell_w)).unwrap_or(u16::MAX);
            let pixel_h = u16::try_from(u32::from(rows).saturating_mul(cell_h)).unwrap_or(u16::MAX);
            let req_size = PaneSize::clamped(cols, rows, pixel_w, pixel_h);

            let current_owner = st.runtime.block_owner(&block_id);
            let caller_cid = origin.ws_client_id().cloned();
            let desired = st.runtime.record_desired_size(
                &block_id,
                caller_cid.clone(),
                u32::from(cols),
                u32::from(rows),
                rfc3339_now(),
            );
            let may_apply = current_owner.is_none() || current_owner == caller_cid;

            let effective = if may_apply {
                let (changed, sz) = st
                    .pty
                    .apply_v2_1_resize(block_id.as_str(), req_size)
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
                if changed {
                    let eff_cw = if sz.cols > 0 { u32::from(sz.pixel_w / sz.cols) } else { 0 };
                    let eff_ch = if sz.rows > 0 { u32::from(sz.pixel_h / sz.rows) } else { 0 };
                    if let Ok(ev_payload) = serde_json::to_value(SizeChangedPayload {
                        columns: u32::from(sz.cols),
                        rows: u32::from(sz.rows),
                        cell_width_px: eff_cw,
                        cell_height_px: eff_ch,
                        owner: caller_cid,
                        principal: Some(auth.principal.clone()),
                    }) {
                        st.publish_terminal_block_event(
                            block_id.as_str(),
                            "size_changed",
                            ev_payload,
                        );
                    }
                }
                sz
            } else {
                st.pty
                    .terminal_size(block_id.as_str())
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?
            };
            let eff_cw = if effective.cols > 0 {
                u32::from(effective.pixel_w / effective.cols)
            } else {
                0
            };
            let eff_ch = if effective.rows > 0 {
                u32::from(effective.pixel_h / effective.rows)
            } else {
                0
            };
            to_json(TerminalSizeResult {
                columns: u32::from(effective.cols),
                rows: u32::from(effective.rows),
                cell_width_px: eff_cw,
                cell_height_px: eff_ch,
                owner: current_owner,
                desired,
            })
        })(),
        "size" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let sz = st
                .pty
                .terminal_size(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let eff_cw = if sz.cols > 0 { u32::from(sz.pixel_w / sz.cols) } else { 0 };
            let eff_ch = if sz.rows > 0 { u32::from(sz.pixel_h / sz.rows) } else { 0 };
            to_json(TerminalSizeResult {
                columns: u32::from(sz.cols),
                rows: u32::from(sz.rows),
                cell_width_px: eff_cw,
                cell_height_px: eff_ch,
                owner: st.runtime.block_owner(&block_id),
                desired: st.runtime.desired_sizes(&block_id),
            })
        })(),
        "format" => (|| {
            let parsed: TerminalFormatArgs = parse_payload(args.as_ref())?;
            let fmt = parsed.format.as_deref().unwrap_or("text");
            if !matches!(fmt, "text" | "vt" | "html") {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    format!("unsupported format {fmt:?}; expected text, vt, or html"),
                ));
            }
            let trim = parsed.trim.unwrap_or(true);
            let unwrap = parsed.unwrap.unwrap_or(false);
            let extras = if fmt == "vt" {
                format_extras_bitmask(&parsed)
            } else {
                0
            };
            let content = st
                .pty
                .format_terminal(block_id.as_str(), fmt, trim, unwrap, extras)
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            to_json(finalize_format_result(st, content, parsed.max_bytes)?)
        })(),
        "capture" => (|| {
            let parsed: TerminalCaptureArgs = parse_payload(args.as_ref())?;
            let content = if parsed.format.is_none()
                && (parsed.lines.is_some() || parsed.ansi.is_some() || parsed.screen.is_some())
            {
                st.pty
                    .capture(
                        block_id.as_str(),
                        parsed.lines.unwrap_or(200),
                        parsed.ansi.unwrap_or(false),
                        parsed.screen.unwrap_or(false),
                    )
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?
            } else {
                let fmt = parsed.format.as_deref().unwrap_or("text");
                if !matches!(fmt, "text" | "vt" | "html") {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("unsupported format {fmt:?}; expected text, vt, or html"),
                    ));
                }
                st.pty
                    .format_terminal(
                        block_id.as_str(),
                        fmt,
                        parsed.trim.unwrap_or(true),
                        parsed.unwrap.unwrap_or(false),
                        0,
                    )
                    .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?
            };
            to_json(finalize_format_result(st, content, parsed.max_bytes)?)
        })(),
        "blob_read" => (|| {
            let parsed: TerminalBlobReadArgs = parse_payload(args.as_ref())?;
            let cap = parsed
                .max_bytes
                .filter(|&n| n > 0)
                .unwrap_or(FORMAT_MAX_BYTES)
                .min(FORMAT_MAX_BYTES) as usize;
            let blobs = st.format_blobs.lock().unwrap_or_else(|e| e.into_inner());
            let Some(full) = blobs.get(parsed.id) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("unknown blob id {}", parsed.id),
                ));
            };
            let total = full.len() as u64;
            let mut start = (parsed.offset as usize).min(full.len());
            while start < full.len() && !full.is_char_boundary(start) {
                start += 1;
            }
            let chunk = slice_utf8_prefix(&full[start..], cap);
            let eof = start + chunk.len() >= full.len();
            to_json(TerminalFormatResult {
                content: chunk.to_string(),
                eof: Some(eof),
                id: Some(parsed.id),
                total: (total > 0).then_some(total),
            })
        })(),
        "process" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.terminal_process_snapshot(block_id.as_str()) {
                Err(e) => Err(RpcError::new(ErrorCode::NotFound, e.to_string())),
                Ok((status, pid_opt, fg_pgid)) => {
                    let (foreground, child, ancestors) =
                        if status == BlockStatus::Running && pid_opt.is_some() {
                            let pid = pid_opt.unwrap();
                            tokio::task::spawn_blocking(move || {
                                kore_pty::binder::probe_terminal_process(pid, fg_pgid)
                            })
                            .await
                            .unwrap_or((None, None, Vec::new()))
                        } else {
                            (None, None, Vec::new())
                        };
                    let effective_exit = last_exit.or_else(|| {
                        (status == BlockStatus::Exited).then(|| {
                            let code = st
                                .pty
                                .get_block(block_id.as_str())
                                .and_then(|b| b.exit_code)
                                .unwrap_or(-1);
                            kore_proto::object_model::LastExit {
                                exit_code: code,
                                error: None,
                            }
                        })
                    });
                    to_json(TerminalProcessResult {
                        foreground,
                        child,
                        ancestors,
                        home: std::env::var("HOME").ok(),
                        last_exit: effective_exit,
                    })
                }
            },
        },
        "program_status" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let Some(status) = st.pty.program_status(block_id.as_str()) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("block not found: {block_id}"),
                ));
            };
            Ok(json!({
                "records": status.rex_records(),
                "activity": status.activity,
                "focused_record_id": status.focused_record_id,
            }))
        })(),
        "program_resume_records" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let Some(records) = st.pty.program_resume_records(block_id.as_str()) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("block not found: {block_id}"),
                ));
            };
            let rex_records: Vec<Value> = records.iter().rev().map(|r| r.to_rex_json()).collect();
            Ok(json!({ "records": rex_records }))
        })(),
        "title" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let title = st
                .pty
                .terminal_title(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            to_json(TerminalTitleResult { title, owner: None })
        })(),
        "pwd" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let pwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            to_json(TerminalPwdResult {
                pwd: (!pwd.is_empty()).then_some(pwd),
                owner: None,
            })
        })(),
        "modes" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let bits = st
                .pty
                .terminal_modes(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let alt_screen = (bits & mode_bits::ALT_SCREEN) != 0;
            let mk_mode = |name: &str, number: u16, set: bool, default_on: bool| -> Value {
                let mut m = serde_json::Map::new();
                m.insert("name".into(), json!(name));
                m.insert("number".into(), json!(number));
                m.insert("set".into(), json!(set));
                m.insert("enabled".into(), json!(set));
                if default_on {
                    m.insert("default".into(), json!(true));
                }
                Value::Object(m)
            };
            let modes = vec![
                mk_mode("cursor_keys", 1, (bits & mode_bits::APP_CURSOR_KEYS) != 0, false),
                mk_mode("wraparound", 7, (bits & mode_bits::AUTO_WRAP) != 0, true),
                mk_mode("cursor_visible", 25, (bits & mode_bits::CURSOR_VISIBLE) != 0, true),
                mk_mode("mouse_event_any", 1003, (bits & mode_bits::MOUSE_ANY) != 0, false),
                mk_mode("focus_event", 1004, (bits & mode_bits::FOCUS_EVENTS) != 0, false),
                mk_mode("mouse_format_sgr", 1006, (bits & mode_bits::MOUSE_SGR) != 0, false),
                mk_mode("alt_screen_save_cursor_clear_enter", 1049, alt_screen, false),
                mk_mode("bracketed_paste", 2004, (bits & mode_bits::BRACKETED_PASTE) != 0, false),
                mk_mode("synchronized_output", 2026, (bits & mode_bits::SYNC_OUTPUT) != 0, false),
            ];
            Ok(json!({
                "screen": if alt_screen { "alternate" } else { "primary" },
                "modes": modes,
            }))
        })(),
        "clipboard_read" => (|| {
            let obj = match args.as_ref() {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "clipboard_read args must be an object",
                    ));
                }
            };
            let id = obj.get("id").and_then(Value::as_u64);
            let offset = obj.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            let max_bytes = obj
                .get("max_bytes")
                .and_then(Value::as_u64)
                .filter(|&n| n > 0)
                .unwrap_or(FORMAT_MAX_BYTES)
                .min(FORMAT_MAX_BYTES) as usize;
            let entry = st
                .pty
                .clipboard_read(block_id.as_str(), id)
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let Some(entry) = entry else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    "no clipboard entry available for block",
                ));
            };
            let total = entry.data.len() as u64;
            let mut start = offset.min(entry.data.len());
            while start < entry.data.len() && !entry.data.is_char_boundary(start) {
                start += 1;
            }
            let chunk = slice_utf8_prefix(&entry.data[start..], max_bytes);
            let eof = start + chunk.len() >= entry.data.len();
            Ok(json!({
                "id": entry.id,
                "data": chunk,
                "total": total,
                "eof": eof,
            }))
        })(),
        "input_mode" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            let (echo, canonical, signals) = st
                .pty
                .terminal_input_mode(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            Ok(json!({
                "echo": echo,
                "canonical": canonical,
                "signals": signals,
            }))
        })(),
        "list_dir" => (|| {
            let obj = match args.as_ref() {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "list_dir args must be an object",
                    ));
                }
            };
            let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
            let base_pwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let base_dir = if base_pwd.trim().is_empty() {
                home.clone()
            } else {
                base_pwd
            };
            let raw_path = obj
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let candidate = if raw_path.is_empty() {
                std::path::PathBuf::from(&base_dir)
            } else if raw_path == "~" {
                std::path::PathBuf::from(&home)
            } else if let Some(rest) = raw_path.strip_prefix("~/") {
                std::path::PathBuf::from(&home).join(rest)
            } else {
                let p = std::path::Path::new(raw_path);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    std::path::PathBuf::from(&base_dir).join(p)
                }
            };
            let target_path =
                match validate_terminal_fs_path(st, auth, &base_dir, &candidate, true) {
                    Ok(p) => p,
                    Err(e) => {
                        return Err(e);
                    }
                };
            let prefix = obj.get("prefix").and_then(Value::as_str).unwrap_or("");
            let include_files = obj.get("files").and_then(Value::as_bool).unwrap_or(true);
            let limit = obj
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(200)
                .clamp(1, 1000) as usize;
            let resolved_str = target_path.display().to_string();
            let rd = match std::fs::read_dir(&target_path) {
                Ok(r) => r,
                Err(e) => {
                    let status = match e.kind() {
                        std::io::ErrorKind::NotFound => "not_found",
                        std::io::ErrorKind::PermissionDenied => "permission_denied",
                        _ => "not_directory",
                    };
                    return Ok(json!({
                        "path": resolved_str,
                        "home": home,
                        "status": status,
                        "entries": [],
                        "truncated": false,
                    }));
                }
            };
            let mut all_entries: Vec<(String, bool, bool)> = Vec::new();
            for ent in rd.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if !prefix.is_empty() && !name.starts_with(prefix) {
                    continue;
                }
                let sym = ent.file_type().map(|t| t.is_symlink()).unwrap_or(false);
                let is_dir = std::fs::metadata(ent.path()).map(|m| m.is_dir()).unwrap_or(false);
                let is_file = !is_dir;
                if is_file && !include_files {
                    continue;
                }
                all_entries.push((name, sym, is_file));
            }
            all_entries.sort_by(|a, b| a.0.cmp(&b.0));
            let truncated = all_entries.len() > limit;
            all_entries.truncate(limit);
            let entries: Vec<Value> = all_entries
                .into_iter()
                .map(|(name, symlink, file)| {
                    let mut e = serde_json::Map::new();
                    e.insert("name".into(), json!(name));
                    if symlink {
                        e.insert("symlink".into(), json!(true));
                    }
                    if file {
                        e.insert("file".into(), json!(true));
                    }
                    Value::Object(e)
                })
                .collect();
            Ok(json!({
                "path": resolved_str,
                "home": home,
                "status": "ok",
                "entries": entries,
                "truncated": truncated,
            }))
        })(),
        "ports" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.terminal_process_snapshot(block_id.as_str()) {
                Err(e) => Err(RpcError::new(ErrorCode::NotFound, e.to_string())),
                Ok((status, pid_opt, _)) => {
                    let shell_pid = (status == BlockStatus::Running).then_some(pid_opt).flatten();
                    let all_ports = tokio::task::spawn_blocking(crate::sysinfo::list_listening_ports)
                        .await
                        .unwrap_or_default();
                    let now_str = rfc3339_now();
                    let mut ports_out = Vec::new();
                    let mut proc_map: BTreeMap<u32, String> = BTreeMap::new();
                    for p in all_ports {
                        let in_tree = match (shell_pid, p.pid) {
                            (Some(spid), Some(ppid)) => {
                                ppid == spid || kore_pty::osc7577::is_pid_in_tree(ppid, spid)
                            }
                            _ => false,
                        };
                        if in_tree {
                            let pid_val = p.pid.unwrap_or(0);
                            proc_map.insert(pid_val, p.process.clone());
                            ports_out.push(json!({
                                "port": p.port,
                                "address": p.bind,
                                "protocol": "tcp",
                                "first_seen_at": now_str,
                                "pid": pid_val,
                            }));
                        }
                    }
                    let processes: Vec<Value> = proc_map
                        .into_iter()
                        .map(|(pid, name)| json!({ "pid": pid, "user_id": 0, "name": name }))
                        .collect();
                    Ok(json!({
                        "status": "ok",
                        "ports": ports_out,
                        "processes": processes,
                    }))
                }
            },
        },
        "command_history" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.command_history(block_id.as_str()) {
                Some(snap) => to_json(snap),
                None => Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("block not found: {block_id}"),
                )),
            },
        },
        "set_theme" => (|| {
            let obj = match args.as_ref() {
                None | Some(Value::Null) => serde_json::Map::new(),
                Some(Value::Object(m)) => m.clone(),
                Some(_) => {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        "set_theme args must be an object",
                    ));
                }
            };
            let valid_hex = |s: &str| -> bool {
                if s.is_empty() {
                    return true;
                }
                let h = s.strip_prefix('#').unwrap_or(s);
                h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit())
            };
            for field in ["foreground", "background", "cursor"] {
                if let Some(v) = obj.get(field).and_then(Value::as_str) {
                    if !valid_hex(v) {
                        return Err(RpcError::new(
                            ErrorCode::BadRequest,
                            format!("invalid hex color for {field}: {v:?}"),
                        ));
                    }
                }
            }
            if let Some(scheme) = obj.get("scheme").and_then(Value::as_str) {
                if !scheme.is_empty() && !matches!(scheme, "dark" | "light") {
                    return Err(RpcError::new(
                        ErrorCode::BadRequest,
                        format!("invalid theme scheme {scheme:?}; expected dark or light"),
                    ));
                }
            }
            st.runtime.set_block_theme(&block_id, Value::Object(obj));
            Ok(json!({}))
        })(),
        "download_begin" => (|| {
            let Some(obj) = args.as_ref().and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "download_begin requires args object with ref and path",
                ));
            };
            let data_ref = obj
                .get("ref")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "download_begin requires ref"))?;
            let raw_path = obj
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "download_begin requires path"))?;
            let cwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let p = std::path::Path::new(raw_path);
            let candidate = if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::path::PathBuf::from(if cwd.is_empty() { "/" } else { &cwd }).join(p)
            };
            let canon = validate_terminal_fs_path(st, auth, &cwd, &candidate, true)?;
            let meta = std::fs::metadata(&canon).map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    RpcError::new(ErrorCode::NotFound, format!("file not found: {raw_path}"))
                } else {
                    RpcError::new(ErrorCode::BadRequest, format!("stat {raw_path}: {e}"))
                }
            })?;
            if !meta.is_file() {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "only regular files can be downloaded",
                ));
            }
            let name = canon
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string();
            let size = meta.len();
            let mtime_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let modified_at = rfc3339_from_unix(mtime_secs);
            let version = format!("\"{size:x}-{mtime_secs:x}\"");
            if obj.get("if_none_match").and_then(Value::as_str) == Some(version.as_str()) {
                return Ok(json!({
                    "not_modified": true,
                    "path": canon.display().to_string(),
                    "name": name,
                    "size": size,
                    "modified_at": modified_at,
                    "version": version,
                }));
            }
            let (ticket, expires_in_ms) = st.data_tickets.mint(
                DataTicketKind::DownloadFile {
                    session_id: session_id.clone(),
                    block_id: block_id.clone(),
                    data_ref_id: data_ref.to_string(),
                    path: canon.clone(),
                    cwd: cwd.clone(),
                    is_owner: Access::Owner.allows(auth.caller),
                    file_size: size,
                },
                Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()),
            );
            Ok(json!({
                "ticket": ticket,
                "expires_in_ms": expires_in_ms,
                "path": canon.display().to_string(),
                "name": name,
                "size": size,
                "modified_at": modified_at,
                "version": version,
            }))
        })(),
        "upload_begin" => (|| {
            let Some(obj) = args.as_ref().and_then(Value::as_object) else {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "upload_begin requires args object with ref, name, and size",
                ));
            };
            let data_ref = obj
                .get("ref")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "upload_begin requires ref"))?;
            let raw_name = obj
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "upload_begin requires name"))?;
            let size = obj.get("size").and_then(Value::as_u64).unwrap_or(0);
            let batch = obj.get("batch").and_then(Value::as_str).map(ToString::to_string);
            let clean_name = std::path::Path::new(raw_name)
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
                .filter(|s| !s.is_empty() && s != "." && s != "..")
                .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "invalid upload filename"))?;
            let cwd = st
                .pty
                .terminal_pwd(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            let dest_dir = if !cwd.is_empty() && std::path::Path::new(&cwd).is_dir() {
                std::path::PathBuf::from(&cwd)
            } else {
                std::env::temp_dir()
            };
            let candidate = dest_dir.join(clean_name);
            let dest_path = validate_terminal_fs_path(st, auth, &cwd, &candidate, false)?;
            let (ticket, expires_in_ms) = st.data_tickets.mint(
                DataTicketKind::UploadFile {
                    session_id: session_id.clone(),
                    block_id: block_id.clone(),
                    data_ref_id: data_ref.to_string(),
                    dest_path,
                    cwd: cwd.clone(),
                    is_owner: Access::Owner.allows(auth.caller),
                    expected_size: size,
                    batch,
                },
                Some(DATA_SUBPROTOCOL_BYTES_V1.to_string()),
            );
            Ok(json!({
                "ticket": ticket,
                "expires_in_ms": expires_in_ms,
            }))
        })(),
        "wake" => match parse_payload::<Empty>(args.as_ref()) {
            Err(e) => Err(e),
            Ok(_) => match st.pty.terminal_process_snapshot(block_id.as_str()) {
                Err(e) => Err(RpcError::new(ErrorCode::NotFound, e.to_string())),
                Ok((BlockStatus::Running, _, _)) => {
                    to_json(TerminalWakeResult { woken: false })
                }
                Ok(_) => match st.pty.wake_block(block_id.as_str()).await {
                    Ok(_) => {
                        st.model_store.set_local_pty(
                            block_id.clone(),
                            Some(LocalPty::Live {
                                home: Some(st.identity.node_id.clone()),
                            }),
                        );
                        to_json(TerminalWakeResult { woken: true })
                    }
                    Err(e) => Err(RpcError::new(ErrorCode::Internal, e.to_string())),
                },
            },
        },
        "clear" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            st.pty
                .clear_terminal(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            Ok(json!({}))
        })(),
        "reset" => (|| {
            let _: Empty = parse_payload(args.as_ref())?;
            st.pty
                .reset_terminal(block_id.as_str())
                .map_err(|e| RpcError::new(ErrorCode::NotFound, e.to_string()))?;
            Ok(json!({}))
        })(),
        other => Err(RpcError::new(
            ErrorCode::NotSupported,
            format!("{TERMINAL_CREATOR}.{other} is not implemented yet"),
        )),
    };

    st.model_store
        .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
    outcome
}

async fn write_terminal_bytes_deduped(
    st: &DaemonState,
    origin: &RpcOrigin,
    block_id: &BlockId,
    is_exited: bool,
    bytes: Vec<u8>,
    client_seq: Option<u64>,
) -> Result<Value, RpcError> {
    if is_exited || bytes.is_empty() {
        return to_json(TerminalWriteResult { bytes_written: 0 });
    }
    if let RpcOrigin::Ws { dedup_key, .. } = origin {
        let seq = client_seq.unwrap_or(0);
        let bytes_written = st
            .input_queues
            .submit_rpc(st, dedup_key, block_id.as_str(), seq, Bytes::from(bytes))
            .await?;
        return to_json(TerminalWriteResult { bytes_written });
    }
    let len = bytes.len() as u64;
    let pending = st
        .pty
        .enqueue_input(block_id.as_str(), Bytes::from(bytes))
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    pending
        .wait()
        .await
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))?;
    to_json(TerminalWriteResult { bytes_written: len })
}
