//! `batch.apply`: apply a short ordered sequence of synchronous control methods.
//!
//! Every operation is validated up front (control method, not recursive, not
//! async/PTY-spawning, not R3, caller allowed, surface allowed), then executed
//! sequentially through [`dispatch_control_method`]. The batch is not
//! transactional: an earlier successful operation stays applied when a later
//! one fails.
//!
//! Inner operations run with a derived [`RpcOrigin`] that preserves the
//! caller's WebSocket identity (attachment checks, undoable holds) but never
//! enqueues its own WS response, so a WS caller receives exactly one response
//! frame for the batch request.

use kore_proto::object_model::{method as lookup_method, parse_payload, ErrorCode, MethodSpec,
    RpcError, Surface};
use kore_proto::registry::{api_operation, RiskLevel};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use crate::auth::AuthContext;
use crate::server::DaemonState;
use super::control::dispatch_control_method;
use super::{RpcIdempotencyCache, RpcOrigin};

const BATCH_MAX_OPS: usize = 64;


#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchApplyRequest {
    ops: Vec<BatchOp>,
    #[serde(default)]
    on_error: OnError,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchOp {
    method: String,
    /// `null` and an absent `args` both mean "no payload"; any other non-object
    /// value is rejected by deserialization.
    #[serde(default)]
    args: Option<Map<String, Value>>,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum OnError {
    #[default]
    Abort,
    Continue,
}

fn bad_request(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::BadRequest, message)
}

/// Validates one operation against the batch rules and returns its method spec.
fn validate_op(
    index: usize,
    op: &BatchOp,
    auth: &AuthContext,
    origin: &RpcOrigin,
) -> Result<&'static MethodSpec, RpcError> {
    let method = op.method.as_str();
    let Some(spec) = lookup_method(method) else {
        return Err(bad_request(format!(
            "batch op {index} ({method}): not a control method"
        )));
    };
    if spec.name == "batch.apply" {
        return Err(bad_request(format!(
            "batch op {index} ({method}): batch.apply cannot call itself"
        )));
    }
    if super::dispatch_table::control_dispatch_class(spec.name)
        == Some(super::dispatch_table::DispatchClass::Async)
    {
        return Err(bad_request(format!(
            "batch op {index} ({method}): method is asynchronous and cannot run inside batch.apply"
        )));
    }
    if api_operation(spec.name).is_some_and(|meta| meta.risk == RiskLevel::R3) {
        return Err(bad_request(format!(
            "batch op {index} ({method}): destructive R3 methods cannot run inside batch.apply"
        )));
    }
    if !spec.access.allows(auth.caller) {
        return Err(bad_request(format!(
            "batch op {index} ({method}): caller not allowed to call {}",
            spec.name
        )));
    }
    if origin.is_rest() && spec.surface == Surface::WsOnly {
        return Err(bad_request(format!(
            "batch op {index} ({method}): {} is only callable over /ws",
            spec.name
        )));
    }
    Ok(spec)
}

/// Origin used for inner operations: keeps the caller's WS identity but
/// suppresses WS responses so only the batch sends a frame.
fn inner_origin(origin: &RpcOrigin) -> RpcOrigin {
    match origin {
        RpcOrigin::Ws {
            client_id,
            dedup_key,
            confirm_token,
            ..
        } => RpcOrigin::Ws {
            client_id: client_id.clone(),
            conn_id: 0,
            dedup_key: dedup_key.clone(),
            request_id: String::new(),
            confirm_token: confirm_token.clone(),
            suppress_response: true,
        },
        RpcOrigin::Rest => RpcOrigin::Rest,
        RpcOrigin::RestConfirmed(tok) => RpcOrigin::RestConfirmed(tok.clone()),
    }
}

pub(super) async fn handle_batch_apply(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let outcome = batch_apply(st, auth, origin, payload).await;
    origin.send_ws_response(st, outcome.clone());
    outcome
}

async fn batch_apply(
    st: &DaemonState,
    auth: &AuthContext,
    origin: &RpcOrigin,
    payload: Option<&Value>,
) -> Result<Value, RpcError> {
    let req: BatchApplyRequest = parse_payload(payload)?;
    if req.ops.is_empty() || req.ops.len() > BATCH_MAX_OPS {
        return Err(bad_request(format!(
            "ops must contain 1..={BATCH_MAX_OPS} entries"
        )));
    }
    if let Some(ref key) = req.idempotency_key {
        RpcIdempotencyCache::validate_key(key)?;
        if let Some(cached) = st.rpc_idempotency.get(&auth.identity, "batch.apply", key) {
            return Ok(cached);
        }
    }

    // Validate all operations before applying any of them.
    let specs: Vec<&'static MethodSpec> = req
        .ops
        .iter()
        .enumerate()
        .map(|(i, op)| validate_op(i, op, auth, origin))
        .collect::<Result<_, _>>()?;

    let inner = inner_origin(origin);
    let mut results: Vec<Value> = Vec::with_capacity(req.ops.len());
    let mut applied: u64 = 0;
    let mut failed: u64 = 0;

    for (i, (op, spec)) in req.ops.iter().zip(specs.iter()).enumerate() {
        let args_value = op.args.as_ref().map(|m| Value::Object(m.clone()));
        // Box the inner future: `batch.apply` cannot nest at runtime, but the
        // compiler still sees the mutual async call graph.
        let outcome = Box::pin(dispatch_control_method(
            st,
            auth,
            &inner,
            spec,
            args_value.as_ref(),
        ))
        .await;
        match outcome {
            Ok(result) => {
                applied += 1;
                results.push(json!({
                    "method": op.method,
                    "ok": true,
                    "result": result,
                }));
            }
            Err(err) => match req.on_error {
                OnError::Abort => {
                    let mut wrapped = err;
                    wrapped.message = format!(
                        "batch op {i} ({}): {}",
                        op.method, wrapped.message
                    );
                    return Err(wrapped);
                }
                OnError::Continue => {
                    failed += 1;
                    results.push(json!({
                        "method": op.method,
                        "ok": false,
                        "error": {
                            "code": err.code,
                            "message": err.message,
                            "status": err.status,
                        },
                    }));
                }
            },
        }
    }

    let value = match req.on_error {
        OnError::Abort => json!({
            "ok": true,
            "results": results,
            "applied": applied,
        }),
        OnError::Continue => json!({
            "ok": failed == 0,
            "results": results,
            "applied": applied,
            "failed": failed,
        }),
    };

    // Only a fully successful batch is replayed by key; a partial continue
    // result must stay retryable.
    if failed == 0 {
        if let Some(ref key) = req.idempotency_key {
            st.rpc_idempotency
                .insert(&auth.identity, "batch.apply", key, value.clone());
        }
    }
    Ok(value)
}
