use std::time::Duration;
use axum::body::Bytes;
use kore_proto::object_model::{is_terminal_block, is_terminal_creator, parse_payload, Attach,
    BlockEntity, BlockEventRequest, BlockId, ClientId, ClientPerformRequest,
    ClientPerformRequestedPayload, ClientPerformResponse, ClientPerformedPayload, ErrorCode, Event,
    InputVerdict, MethodSpec, RpcError, SessionId, TERMINAL_METHODS};
use serde_json::{json, Value};
use crate::auth::AuthContext;
use crate::identity::mint_uuid_v7_string;
use crate::server::DaemonState;
use super::input::{encode_block_input_event, encode_key_with_mods};
use super::remote::{forward_rpc_to_peer, resolve_remote_route_for_block};
use super::terminal::handle_terminal_method;
use super::{RpcOrigin, check_session_and_attach, dispatch_rpc, to_json};

// ---------------------------------------------------------------------------
// Async `client.perform`
// ---------------------------------------------------------------------------

pub(super) async fn handle_client_perform(
    st: &DaemonState,
    _auth: &AuthContext,
    origin: &RpcOrigin,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let req: ClientPerformRequest = match parse_payload(payload) {
        Ok(r) => r,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if req.action.trim().is_empty() {
        let err = RpcError::new(ErrorCode::BadRequest, "action must not be empty");
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
        return Err(err);
    }

    // Verify target client exists and is connected
    let target_check = match st.event_bus.inspect_client(&req.client_id) {
        None => Err(RpcError::new(
            ErrorCode::NotFound,
            format!("no client {}", req.client_id),
        )),
        Some(_) if !st.event_bus.is_client_connected(&req.client_id) => Err(RpcError::new(
            ErrorCode::ClientUnavailable,
            format!("client {} is disconnected", req.client_id),
        )),
        Some(_) => Ok(()),
    };
    if let Err(e) = target_check {
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
        return Err(e);
    }

    let timeout_ms = req.effective_timeout_ms();
    let call_id = format!("call:{}", mint_uuid_v7_string());
    let requested_by = origin
        .ws_client_id()
        .cloned()
        .unwrap_or_else(|| ClientId::new("client:rest"));
    let rx = st
        .runtime
        .register_perform(call_id.clone(), req.client_id.clone());

    st.event_bus.publish(
        Event::ClientPerformRequested(ClientPerformRequestedPayload {
            call_id: call_id.clone(),
            action: req.action.clone(),
            args: req.args.clone(),
            origin: req.origin.clone(),
            session_id: req.session_id.clone(),
            block_id: req.block_id.clone(),
            requested_by: requested_by.clone(),
            timeout_ms: timeout_ms.min(u32::MAX as u64) as u32,
        }),
        Some(&req.client_id),
        Some(call_id.clone()),
    );

    let outcome: Result<Value, RpcError> =
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(Ok(result))) => {
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: None,
                    }),
                    None,
                    None,
                );
                to_json(ClientPerformResponse {
                    performed_by: req.client_id,
                    result,
                })
            }
            Ok(Ok(Err(err))) => {
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: Some(err.code),
                    }),
                    None,
                    None,
                );
                Err(err)
            }
            Ok(Err(_closed)) => {
                st.event_bus.mark_call_ended(&req.client_id, &call_id);
                let err = RpcError::new(
                    ErrorCode::ClientUnavailable,
                    format!("client {} became unavailable", req.client_id),
                );
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: Some(err.code),
                    }),
                    None,
                    None,
                );
                Err(err)
            }
            Err(_elapsed) => {
                st.runtime.cancel_perform(&call_id);
                st.event_bus.mark_call_ended(&req.client_id, &call_id);
                let err = RpcError::new(
                    ErrorCode::Timeout,
                    format!("client.perform timed out after {timeout_ms}ms"),
                );
                st.event_bus.publish(
                    Event::ClientPerformed(ClientPerformedPayload {
                        client_id: req.client_id.clone(),
                        requested_by,
                        action: req.action,
                        error: Some(err.code),
                    }),
                    None,
                    None,
                );
                Err(err)
            }
        };

    st.model_store
        .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
    outcome
}

pub(super) async fn handle_client_action(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    _spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let parse_res = (|| -> Result<
        (
            Option<String>,
            Option<String>,
            Option<Value>,
            Option<SessionId>,
            Option<BlockId>,
        ),
        RpcError,
    > {
        let Some(obj) = payload.and_then(Value::as_object) else {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "client.action requires JSON object payload",
            ));
        };
        if obj.get("origin").and_then(Value::as_str) == Some("script") {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "origin 'script' is not allowed on client.action",
            ));
        }
        let action = obj
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let inline_code = obj
            .get("code")
            .or_else(|| obj.get("script"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if action.is_none() && inline_code.is_none() {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "client.action requires action or code/script",
            ));
        }
        let args = match obj.get("args") {
            None | Some(Value::Null) => None,
            Some(v @ Value::Object(_)) => Some(v.clone()),
            Some(_) => {
                return Err(RpcError::new(
                    ErrorCode::BadRequest,
                    "client.action args must be a JSON object",
                ));
            }
        };
        let session_id = obj
            .get("session_id")
            .and_then(Value::as_str)
            .map(SessionId::new);
        let block_id = obj
            .get("block_id")
            .and_then(Value::as_str)
            .map(BlockId::new);
        if block_id.is_some() && session_id.is_none() {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "block_id requires session_id",
            ));
        }
        Ok((action, inline_code, args, session_id, block_id))
    })();

    let (action_opt, inline_code_opt, args, session_id, block_id) = match parse_res {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    // 0. Inline script / `-e CODE` evaluation: supports `rex.call("method", {...})` /
    //    `kore.call("method", {...})`, `rex.do("action", {...})`, or literal return values.
    if let Some(code) = inline_code_opt {
        let eval_res = eval_client_script(
            st,
            auth,
            &code,
            action_opt.as_deref(),
            args.as_ref(),
            session_id.as_ref(),
            block_id.as_ref(),
        )
        .await;
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, eval_res.clone()));
        return eval_res;
    }

    let action = action_opt.unwrap_or_default();

    // 1. Dotted `<creator>.<method>` block action/method.
    if let Some((creator, short)) = action.rsplit_once('.') {
        if is_terminal_creator(creator) {
            if let Some(&method_name) = TERMINAL_METHODS.iter().find(|&&m| m == short) {
                let target_res: Result<(SessionId, BlockId), RpcError> =
                    st.model_store.read_locked(|store| {
                    let sid = session_id.clone().ok_or_else(|| {
                        RpcError::new(
                            ErrorCode::BadRequest,
                            "block action requires session_id",
                        )
                    })?;
                    check_session_and_attach(st, store, origin, "client.action", Attach::Any, Some(&sid))?;
                    let bid = if let Some(b) = block_id.clone() {
                        b
                    } else {
                        let sess = store
                            .sessions
                            .iter()
                            .find(|s| s.session_id == sid)
                            .ok_or_else(|| RpcError::new(ErrorCode::SessionNotFound, format!("no session {sid}")))?;
                        let aid = sess.active_window_id.as_ref().ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "session has no focused block")
                        })?;
                        let win = sess.windows.iter().find(|w| &w.window_id == aid).ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "session has no focused block")
                        })?;
                        win.focused_block_id.clone().ok_or_else(|| {
                            RpcError::new(ErrorCode::Conflict, "session has no focused block")
                        })?
                    };
                    Ok((sid, bid))
                });
                let (sid, bid) = match target_res {
                    Ok(v) => v,
                    Err(e) => {
                        st.model_store
                            .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
                        return Err(e);
                    }
                };
                // Execute via `RpcOrigin::Rest` internally so we wrap the response cleanly.
                let inner_res = handle_terminal_method(
                    st,
                    auth,
                    &RpcOrigin::Rest,
                    &action,
                    method_name,
                    sid,
                    bid,
                    args,
                    None,
                )
                .await;
                let wrapped = inner_res.map(|result| {
                    json!({
                        "result": result,
                        "client_actions": [],
                    })
                });
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, wrapped.clone()));
                return wrapped;
            }
        }
    }

    // 2. Configured action from `kore.toml`.
    if let Some(cfg_act) = st.keymap.get_configured_action(&action) {
        if let Some(ref delegate) = cfg_act.delegate {
            let mut next_payload = json!({
                "action": delegate,
                "args": args.or(cfg_act.args),
            });
            if let Some(sid) = session_id {
                next_payload["session_id"] = json!(sid);
            }
            if let Some(bid) = block_id {
                next_payload["block_id"] = json!(bid);
            }
            let inner = Box::pin(handle_client_action(
                st,
                auth,
                &RpcOrigin::Rest,
                _spec,
                Some(&next_payload),
            ))
            .await;
            let outcome = inner.map(|mut v| {
                if let Some(arr) = v.get_mut("client_actions").and_then(Value::as_array_mut) {
                    arr.extend(cfg_act.client_actions.clone());
                }
                v
            });
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
            return outcome;
        }
        let resp = Ok(json!({
            "client_actions": cfg_act.client_actions,
        }));
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, resp.clone()));
        return resp;
    }

    let err = RpcError::new(ErrorCode::NotFound, format!("unknown action {action:?}"));
    st.model_store
        .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
    Err(err)
}

fn parse_lua_call_expr(expr: &str) -> Option<(String, Option<Value>)> {
    let trimmed = expr.trim().trim_start_matches("return").trim().trim_end_matches(';').trim();
    let rest = trimmed
        .strip_prefix("rex.call(")
        .or_else(|| trimmed.strip_prefix("kore.call("))?;
    let inner = rest.strip_suffix(')')?.trim();
    let (quote_ch, after_q) = if let Some(r) = inner.strip_prefix('"') {
        ('"', r)
    } else if let Some(r) = inner.strip_prefix('\'') {
        ('\'', r)
    } else {
        return None;
    };
    let end_q = after_q.find(quote_ch)?;
    let method = after_q[..end_q].trim().to_string();
    let tail = after_q[end_q + 1..].trim();
    let arg_val = if let Some(after_comma) = tail.strip_prefix(',') {
        let raw_arg = after_comma.trim();
        if raw_arg.is_empty() || raw_arg == "nil" {
            None
        } else if let Ok(v) = serde_json::from_str::<Value>(raw_arg) {
            Some(v)
        } else if raw_arg.starts_with('{') && raw_arg.ends_with('}') {
            // Best-effort Lua table `{ key = "val", n = 2 }` -> JSON object
            let mut map = serde_json::Map::new();
            let body = raw_arg[1..raw_arg.len() - 1].trim();
            for pair in body.split(',') {
                let pair = pair.trim();
                if pair.is_empty() {
                    continue;
                }
                if let Some((k, v)) = pair.split_once('=') {
                    let kk = k.trim().trim_matches('"').trim_matches('\'').to_string();
                    let vv_raw = v.trim();
                    let vv = if (vv_raw.starts_with('"') && vv_raw.ends_with('"'))
                        || (vv_raw.starts_with('\'') && vv_raw.ends_with('\''))
                    {
                        Value::String(vv_raw[1..vv_raw.len() - 1].to_string())
                    } else if let Ok(parsed) = serde_json::from_str::<Value>(vv_raw) {
                        parsed
                    } else {
                        Value::String(vv_raw.to_string())
                    };
                    map.insert(kk, vv);
                }
            }
            Some(Value::Object(map))
        } else {
            None
        }
    } else {
        None
    };
    Some((method, arg_val))
}

async fn eval_client_script(
    st: &DaemonState,
    auth: &AuthContext,
    code: &str,
    _named_action: Option<&str>,
    args: Option<&Value>,
    session_id: Option<&SessionId>,
    block_id: Option<&BlockId>,
) -> Result<Value, RpcError> {
    let mut last_result = Value::Null;
    let mut executed = false;

    for raw_line in code.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") || trimmed.starts_with('#') {
            continue;
        }
        if let Some((method, mut payload)) = parse_lua_call_expr(trimmed) {
            if let Some(sid) = session_id {
                let obj = payload.get_or_insert_with(|| json!({}));
                if let Some(m) = obj.as_object_mut() {
                    m.entry("session_id".to_string()).or_insert_with(|| json!(sid));
                    if let Some(bid) = block_id {
                        m.entry("block_id".to_string()).or_insert_with(|| json!(bid));
                    }
                }
            }
            let res = Box::pin(dispatch_rpc(
                st,
                auth,
                &RpcOrigin::Rest,
                &method,
                payload.as_ref(),
            ))
            .await?;
            last_result = res;
            executed = true;
            continue;
        }
        if let Some(ret) = trimmed.strip_prefix("return") {
            let expr = ret.trim().trim_end_matches(';').trim();
            if expr == "rex.args" || expr == "kore.args" {
                last_result = args.cloned().unwrap_or_else(|| json!({}));
                executed = true;
                continue;
            }
            if (expr.starts_with('"') && expr.ends_with('"') && expr.len() >= 2)
                || (expr.starts_with('\'') && expr.ends_with('\'') && expr.len() >= 2)
            {
                last_result = Value::String(expr[1..expr.len() - 1].to_string());
                executed = true;
                continue;
            }
            if let Ok(val) = serde_json::from_str::<Value>(expr) {
                last_result = val;
                executed = true;
                continue;
            }
        }
    }

    if !executed {
        if let Ok(val) = serde_json::from_str::<Value>(code.trim()) {
            last_result = val;
        } else {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "unsupported script expression; use rex.call(\"method\", {...}) / kore.call(...) or return <value>",
            ));
        }
    }

    Ok(json!({
        "result": last_result,
        "client_actions": [],
    }))
}

pub(super) async fn handle_client_key(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let parsed = (|| -> Result<(SessionId, Option<BlockId>, serde_json::Map<String, Value>, Vec<String>), RpcError> {
        let Some(obj) = payload.and_then(Value::as_object) else {
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                "client.key requires JSON object payload",
            ));
        };
        let sid_str = obj
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "client.key requires session_id"))?;
        let sid = SessionId::new(sid_str);
        let bid = obj.get("block_id").and_then(Value::as_str).map(BlockId::new);
        let key_obj = obj
            .get("key")
            .and_then(Value::as_object)
            .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "client.key requires key object"))?
            .clone();
        let mut prefix = Vec::new();
        if let Some(arr) = obj.get("prefix").and_then(Value::as_array) {
            for item in arr {
                let s = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RpcError::new(ErrorCode::BadRequest, "invalid key in prefix"))?;
                prefix.push(s.to_string());
            }
        }
        Ok((sid, bid, key_obj, prefix))
    })();

    let (session_id, opt_block_id, key_obj, prefix) = match parsed {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    let target_check = st.model_store.read_locked(|store| {
        check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&session_id))?;
        let target_blk: Option<(BlockEntity, bool)> = if let Some(ref bid) = opt_block_id {
            let Some(b) = store.block(bid).filter(|b| b.session_id == session_id) else {
                return Err(RpcError::new(
                    ErrorCode::NotFound,
                    format!("no block {bid} in session {session_id}"),
                ));
            };
            Some((b.clone(), store.is_local(b)))
        } else {
            let focused_id = store
                .sessions
                .iter()
                .find(|s| s.session_id == session_id)
                .and_then(|s| {
                    let aid = s.active_window_id.as_ref()?;
                    let w = s.windows.iter().find(|w| &w.window_id == aid)?;
                    w.focused_block_id.clone()
                });
            focused_id
                .and_then(|bid| store.block(&bid))
                .map(|b| (b.clone(), store.is_local(b)))
        };
        Ok(target_blk)
    });

    let target_blk = match target_check {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };

    // Check script / `kore.toml` bindings first on press/repeat.
    let key_action = key_obj
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("press");
    if matches!(key_action, "press" | "repeat") {
        let mut chord = String::new();
        let mods = key_obj.get("mods").and_then(Value::as_str).unwrap_or("");
        if !mods.is_empty() {
            chord.push_str(mods);
            chord.push('+');
        }
        let kname = key_obj
            .get("key")
            .and_then(Value::as_str)
            .unwrap_or("");
        let short_key = kname
            .strip_prefix("key_")
            .or_else(|| kname.strip_prefix("digit_"))
            .unwrap_or(kname);
        chord.push_str(short_key);
        let mut seq = prefix;
        seq.push(chord);
        if let Some(binding) = st.keymap.find_key_binding(origin.ws_client_id(), &seq) {
            let mut act_payload = json!({
                "action": binding.action,
                "origin": "key",
                "session_id": session_id,
            });
            if let Some(ref a) = binding.args {
                act_payload["args"] = a.clone();
            }
            if let Some((ref blk, _)) = target_blk {
                act_payload["block_id"] = json!(blk.block_id);
            }
            let _ = handle_client_action(st, auth, &RpcOrigin::Rest, spec, Some(&act_payload)).await;
            let ok = Ok(json!({ "handled": true }));
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, ok.clone()));
            return ok;
        }
    }

    // Forward key to the target block if any.
    if let Some((blk, is_local)) = target_blk {
        if key_action != "release" {
            if !is_local {
                if let Some(route) = resolve_remote_route_for_block(st, &blk) {
                    let _ = forward_rpc_to_peer(
                        st,
                        &route.peer_base_url,
                        &route.peer_token,
                        "block.event",
                        &json!({
                            "session_id": route.peer_session_id,
                            "block_id": route.peer_block_id,
                            "event": { "type": "key", "payload": Value::Object(key_obj) },
                        }),
                    )
                    .await;
                }
            } else if blk.last_exit.is_none() {
                let vt_modes = st.pty.terminal_modes(blk.block_id.as_str()).unwrap_or(0);
                if let Ok(bytes) = encode_key_with_mods(&key_obj, vt_modes) {
                    if !bytes.is_empty() {
                        let _ = st.pty.write_input(blk.block_id.as_str(), Bytes::from(bytes));
                    }
                }
            }
        }
    }

    let ok = Ok(json!({ "handled": false }));
    st.model_store
        .read_locked(|_| origin.send_ws_response(st, ok.clone()));
    ok
}

// ---------------------------------------------------------------------------
// `block.event` with shared `InputDedupKey` & `keep_open` discard
// ---------------------------------------------------------------------------

pub(super) async fn handle_block_event(
    st: &DaemonState,
    _auth: &AuthContext,
    origin: &RpcOrigin,
    spec: &'static MethodSpec,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let pre = st.model_store.read_locked(|store| {
        let req: BlockEventRequest = parse_payload(payload)?;
        check_session_and_attach(st, store, origin, spec.name, spec.attach, Some(&req.session_id))?;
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
            if req.event.kind == "focus" {
                return Ok((req, blk.clone(), true, Vec::new()));
            }
            return Err(RpcError::new(
                ErrorCode::BadRequest,
                format!(
                    "block {} (flavor {:?}) is not a terminal block",
                    req.block_id, blk.flavor
                ),
            ));
        }
        let is_local = store.is_local(blk);
        let vt_modes = if is_local {
            st.pty.terminal_modes(req.block_id.as_str()).unwrap_or(0)
        } else {
            0
        };
        let bytes = encode_block_input_event(&req.event, vt_modes)?;
        Ok((req, blk.clone(), is_local, bytes))
    });

    let (req, blk_entity, is_local, bytes) = match pre {
        Ok(v) => v,
        Err(e) => {
            st.model_store
                .read_locked(|_| origin.send_ws_response(st, Err(e.clone())));
            return Err(e);
        }
    };
    if !is_terminal_block(&blk_entity.creator_name, &blk_entity.flavor) {
        let ok = Ok(json!({}));
        st.model_store
            .read_locked(|_| origin.send_ws_response(st, ok.clone()));
        return ok;
    }
    let is_exited = blk_entity.last_exit.is_some();

    if !is_local {
        let outcome = if let Some(route) = resolve_remote_route_for_block(st, &blk_entity) {
            let mut fwd = json!({
                "session_id": route.peer_session_id,
                "block_id": route.peer_block_id,
                "event": req.event,
            });
            if let Some(cs) = req.client_seq {
                fwd["client_seq"] = json!(cs);
            }
            forward_rpc_to_peer(st, &route.peer_base_url, &route.peer_token, "block.event", &fwd).await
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

    // Deduplicate on WS when `client_seq` is present; REST ignores `client_seq` per spec.
    let dedup_seq = match (origin, req.client_seq) {
        (RpcOrigin::Ws { dedup_key, .. }, Some(seq)) if seq > 0 => Some((dedup_key.clone(), seq)),
        _ => None,
    };

    if let Some((ref key, seq)) = dedup_seq {
        let verdict = st
            .input_dedup
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reserve(key, req.block_id.as_str(), seq);
        match verdict {
            InputVerdict::Duplicate => {
                let ok = Ok(json!({}));
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, ok.clone()));
                return ok;
            }
            InputVerdict::InFlight => {
                let err = RpcError::new(ErrorCode::Conflict, "in_flight");
                st.model_store
                    .read_locked(|_| origin.send_ws_response(st, Err(err.clone())));
                return Err(err);
            }
            InputVerdict::Write => {}
        }
    }

    // Exited `keep_open` block accepts and silently discards input (Q13).
    let write_res = if is_exited || bytes.is_empty() {
        Ok(())
    } else {
        st.pty
            .write_input(req.block_id.as_str(), Bytes::from(bytes))
            .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
    };

    if let Some((ref key, seq)) = dedup_seq {
        let mut cache = st.input_dedup.lock().unwrap_or_else(|e| e.into_inner());
        if write_res.is_ok() {
            cache.commit(key, req.block_id.as_str(), seq);
        } else {
            cache.rollback(key, req.block_id.as_str(), seq);
        }
    }

    let outcome = write_res.map(|_| json!({}));
    st.model_store
        .read_locked(|_| origin.send_ws_response(st, outcome.clone()));
    outcome
}
