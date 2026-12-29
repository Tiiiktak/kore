//! Kore v2.1 typed RPC & WebSocket control client (`POST /api/v2/call/:method`
//! and `/ws` `kore.control.v2`).
//!
//! Speaks `kore_proto::object_model` types end-to-end, enforces Rex CLI-side
//! target validation (`check_cli_target` -> exit 2), formats `target.resolve`
//! `not_found` / `ambiguous` errors with Rex's exact exit-3 shapes, and maps
//! server `ErrorCode` responses strictly to Q16 CLI exit codes.

use std::collections::VecDeque;
use std::io::{self, IsTerminal, Read};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use kore_proto::object_model::{
    check_cli_target, check_explicit_cli_target, short_id, CliCommand, CliFailure, ClientFrame,
    ClientKind, ClientSelfInfo, ConfirmationChallenge,
    ControlHello, ControlWelcome, ErrorCode, EventFrame, Platform, RequestFrame, ResolveResult,
    ResolveStatus, RpcError, ServerFrame, TargetContext, TargetKind, TargetRef,
    TargetResolveRequest, TargetResolveResponse, TargetScope, KORE_API_MIN_REVISION,
    KORE_API_REVISION,
};
use kore_proto::APP_VERSION;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message as WsMsg;

use crate::client::{pct_encode, HttpStatusError, KoreClient};
use crate::exit::CliExitError;
use crate::ws::{connect_ws, WsSink, WsStream};

/// Typed v2.1 control client backed by `KoreClient` (local UDS or HTTP(S)).
#[derive(Clone)]
pub struct V21Client {
    client: KoreClient,
    explicit_server: bool,
    confirm_token: Option<String>,
}

impl V21Client {
    pub fn new(client: KoreClient, explicit_server: bool) -> Self {
        Self {
            client,
            explicit_server,
            confirm_token: None,
        }
    }

    pub fn with_confirm(mut self, confirm_token: Option<String>) -> Self {
        self.confirm_token = confirm_token.filter(|s| !s.trim().is_empty());
        self
    }

    pub fn raw_client(&self) -> &KoreClient {
        &self.client
    }

    /// Build `TargetContext` from environment (`KORE_BLOCK`/`KORE_SESSION`/`KORE_CLIENT`,
    /// falling back to `REX_*`), dropping local pane/session context when `-S` or `-N/--node`
    /// targets another server/node so local IDs never leak into remote resolution.
    pub fn target_context(&self) -> TargetContext {
        let remote_scoped = self.explicit_server || self.client.default_node.is_some();
        let block_id = if remote_scoped {
            None
        } else {
            env_nonempty("KORE_BLOCK")
                .or_else(|| env_nonempty("REX_BLOCK"))
                .map(kore_proto::object_model::BlockId::new)
        };
        let session_id = if remote_scoped {
            None
        } else {
            env_nonempty("KORE_SESSION")
                .or_else(|| env_nonempty("REX_SESSION"))
                .map(kore_proto::object_model::SessionId::new)
        };
        let client_id = self
            .client
            .client_target
            .clone()
            .or_else(|| env_nonempty("KORE_CLIENT"))
            .or_else(|| env_nonempty("REX_CLIENT"))
            .map(kore_proto::object_model::ClientId::new);

        TargetContext {
            block_id,
            client_id,
            session_id,
        }
    }

    /// Invoke a typed v2.1 control RPC over `POST /api/v2/call/:method`.
    pub async fn call<Req, Resp>(&self, method: &str, req: &Req) -> Result<Resp>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
    {
        let payload = serde_json::to_value(req)?;
        let val = self.call_raw(method, Some(&payload), CliCommand::Api).await?;
        serde_json::from_value(val)
            .map_err(|e| CliExitError::runtime(format!("decode {method} response: {e}")).into())
    }

    /// Invoke a v2.1 control RPC with an optional raw JSON payload and explicit
    /// command class (distinguishing `api call` vs `block call` Q16 exit mapping).
    pub async fn call_raw(
        &self,
        method: &str,
        payload: Option<&Value>,
        cmd: CliCommand,
    ) -> Result<Value> {
        self.call_raw_with_confirm(method, payload, cmd, None).await
    }

    /// Invoke a v2.1 control RPC carrying an optional single-use `X-Kore-Confirm` token.
    pub async fn call_raw_with_confirm(
        &self,
        method: &str,
        payload: Option<&Value>,
        cmd: CliCommand,
        confirm_token: Option<&str>,
    ) -> Result<Value> {
        let path = format!("/api/v2/call/{}", pct_encode(method));
        let empty = json!({});
        let body = payload.unwrap_or(&empty);
        match self
            .client
            .api_with_confirm("POST", &path, Some(body), confirm_token)
            .await
        {
            Ok(v) => Ok(v),
            Err(err) => Err(map_rest_rpc_error(err, cmd)),
        }
    }

    /// Invoke a high-blast-radius destructive RPC with automatic 2FA confirmation:
    /// - If `confirm_token` is supplied, sends it immediately;
    /// - If the daemon returns `confirmation_required(challenge)`:
    ///   - In an interactive human TTY (and not inside an Agent `$KORE_BLOCK`), prompts
    ///     for exact confirmation on stderr/stdin and retries with `X-Kore-Confirm`;
    ///   - In non-interactive / Agent shells, routes a `ui.prompt` confirmation dialog
    ///     to the connected Web/App client (30s timeout) so the human approves in UI;
    ///     if rejected or no UI client is connected, refuses cleanly with exit 2 and
    ///     prints the full impact summary + token.
    pub async fn call_destructive_2fa<Req, Resp>(
        &self,
        method: &str,
        req: &Req,
        explicit_confirm: Option<&str>,
    ) -> Result<Resp>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
    {
        let payload = serde_json::to_value(req)?;
        let path = format!("/api/v2/call/{}", pct_encode(method));
        let eff_confirm = explicit_confirm.or(self.confirm_token.as_deref());
        match self
            .client
            .api_with_confirm("POST", &path, Some(&payload), eff_confirm)
            .await
        {
            Ok(v) => serde_json::from_value(v)
                .map_err(|e| CliExitError::runtime(format!("decode {method} response: {e}")).into()),
            Err(err) => {
                let challenge: Option<ConfirmationChallenge> = err
                    .downcast_ref::<HttpStatusError>()
                    .and_then(|h| h.confirmation.clone());
                let Some(ch) = challenge else {
                    return Err(map_rest_rpc_error(err, CliCommand::Api));
                };
                let approved = self.obtain_2fa_approval(&ch).await?;
                if !approved {
                    return Err(CliExitError::usage(format!(
                        "aborted: {} (to confirm explicitly, re-run with --confirm {})",
                        ch.summary, ch.token
                    ))
                    .into());
                }
                let val = self
                    .call_raw_with_confirm(method, Some(&payload), CliCommand::Api, Some(&ch.token))
                    .await?;
                serde_json::from_value(val).map_err(|e| {
                    CliExitError::runtime(format!("decode {method} response: {e}")).into()
                })
            }
        }
    }

    async fn obtain_2fa_approval(&self, ch: &ConfirmationChallenge) -> Result<bool> {
        let in_agent_pane = env_nonempty("KORE_BLOCK").is_some();
        if !in_agent_pane && io::stdin().is_terminal() && io::stderr().is_terminal() {
            eprintln!("WARNING: {}", ch.summary);
            if !ch.active_agents.is_empty() {
                eprintln!("  Active agents: {}", ch.active_agents.join(", "));
            }
            if !ch.affected_blocks.is_empty() {
                eprintln!("  Affected blocks:");
                for b in &ch.affected_blocks {
                    eprintln!("    - {b}");
                }
            }
            let expected = if !ch.target_label.is_empty() {
                ch.target_label.as_str()
            } else {
                "yes"
            };
            eprint!("Type \"{expected}\" (or \"yes\") to confirm: ");
            let _ = io::Write::flush(&mut io::stderr());
            let mut line = String::new();
            io::stdin().read_line(&mut line)?;
            let ans = line.trim();
            return Ok(ans.eq_ignore_ascii_case("yes") || ans == expected);
        }

        // Non-interactive / Agent pane: route a live `ui.prompt` to the Hub's connected
        // Workbench Web/App client (clearing `default_node` so `-N <peer>` still reaches
        // the user's Hub browser, and bumping HTTP timeout to >=35s so the 28s modal never
        // gets truncated by CLI's 10s default `--timeout`).
        let mut hub_raw = self.client.clone();
        hub_raw.default_node = None;
        hub_raw.timeout = hub_raw.timeout.max(Duration::from_secs(35));
        let hub_v21 = V21Client::new(hub_raw, false);
        if let Ok(client_ref) = hub_v21.resolve_client(None).await {
            if let Some(cid) = client_ref.client_id {
                let prompt_req = json!({
                    "client_id": cid.0,
                    "action": "ui.prompt",
                    "args": {
                        "kind": "destructive",
                        "title": format!("Confirm {}", ch.action),
                        "message": ch.summary,
                        "target_id": ch.target_id,
                        "target_label": ch.target_label,
                        "block_count": ch.block_count,
                        "active_agents": ch.active_agents,
                        "affected_blocks": ch.affected_blocks,
                        "confirm_token": ch.token,
                    },
                    "timeout_ms": 28_000,
                });
                if let Ok(resp) = hub_v21
                    .call_raw("client.perform", Some(&prompt_req), CliCommand::Api)
                    .await
                {
                    let accepted = resp
                        .get("result")
                        .and_then(|r| r.get("accepted"))
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false);
                    return Ok(accepted);
                }
            }
        }

        eprintln!("BLOCKED (2FA confirmation required): {}", ch.summary);
        if !ch.active_agents.is_empty() {
            eprintln!("  Active agents: {}", ch.active_agents.join(", "));
        }
        eprintln!(
            "  Re-run with `--confirm {}` within {}s to authorize.",
            ch.token, ch.expires_in_secs
        );
        Ok(false)
    }

    /// Open a streaming `/ws` `kore.control.v2` control connection and complete
    /// the mandatory `hello` -> `welcome` handshake.
    pub async fn ws_connect(&self) -> Result<WsControlConn> {
        WsControlConn::connect(&self.client).await
    }

    /// Resolve one or more target queries via `target.resolve` with CLI-side
    /// control-character validation (exit 2) and Rex not-found / ambiguous
    /// formatting (exit 3).
    pub async fn resolve_targets(
        &self,
        kinds: Vec<TargetKind>,
        queries: Vec<String>,
        scope: Option<TargetScope>,
    ) -> Result<Vec<TargetRef>> {
        self.resolve_targets_mode(kinds, queries, scope, true).await
    }

    /// Strict explicit-only resolution (Universal Invariant I1): rejects empty or
    /// whitespace-only target queries AND sets `allow_implicit_default = Some(false)`
    /// so destructive / mutating commands can NEVER silently fall back to `default`
    /// session / active window / focused block.
    pub async fn resolve_targets_explicit(
        &self,
        kinds: Vec<TargetKind>,
        queries: Vec<String>,
        scope: Option<TargetScope>,
    ) -> Result<Vec<TargetRef>> {
        self.resolve_targets_mode(kinds, queries, scope, false).await
    }

    async fn resolve_targets_mode(
        &self,
        kinds: Vec<TargetKind>,
        queries: Vec<String>,
        scope: Option<TargetScope>,
        allow_implicit_default: bool,
    ) -> Result<Vec<TargetRef>> {
        if !allow_implicit_default && queries.is_empty() {
            return Err(CliExitError::usage("target cannot be empty").into());
        }
        for q in &queries {
            if allow_implicit_default {
                validate_cli_target(q)?;
            } else {
                check_explicit_cli_target(q).map_err(CliExitError::usage)?;
            }
        }
        if let Some(ref sc) = scope {
            if let Some(ref s) = sc.session {
                check_explicit_cli_target(s).map_err(CliExitError::usage)?;
            }
            if let Some(ref w) = sc.window {
                check_explicit_cli_target(w).map_err(CliExitError::usage)?;
            }
        }
        let ctx = self.target_context();
        let req = TargetResolveRequest {
            kinds: kinds.clone(),
            queries,
            context: Some(ctx),
            scope,
            allow_implicit_default: if allow_implicit_default { None } else { Some(false) },
        };
        let resp: TargetResolveResponse = self.call("target.resolve", &req).await?;
        let mut out = Vec::with_capacity(resp.results.len());
        for res in resp.results {
            match res.status {
                ResolveStatus::Resolved => {
                    let Some(t) = res.target else {
                        return Err(CliExitError::not_found(format_not_found(&kinds, &res)).into());
                    };
                    out.push(t);
                }
                ResolveStatus::NotFound => {
                    return Err(CliExitError::not_found(format_not_found(&kinds, &res)).into());
                }
                ResolveStatus::Ambiguous => {
                    return Err(CliExitError::not_found(format_ambiguous(&kinds, &res)).into());
                }
            }
        }
        Ok(out)
    }

    pub async fn resolve_sessions_explicit(&self, queries: &[String]) -> Result<Vec<TargetRef>> {
        self.resolve_targets_explicit(vec![TargetKind::Session], queries.to_vec(), None)
            .await
    }

    pub async fn resolve_windows_explicit(
        &self,
        session: Option<&str>,
        queries: &[String],
    ) -> Result<Vec<TargetRef>> {
        let scope = make_scope_strict(session, None)?;
        self.resolve_targets_explicit(vec![TargetKind::Window], queries.to_vec(), scope)
            .await
    }

    pub async fn resolve_blocks_explicit(
        &self,
        session: Option<&str>,
        window: Option<&str>,
        queries: &[String],
    ) -> Result<Vec<TargetRef>> {
        let scope = make_scope_strict(session, window)?;
        self.resolve_targets_explicit(vec![TargetKind::Block], queries.to_vec(), scope)
            .await
    }

    pub async fn resolve_block_opt_explicit(
        &self,
        session: Option<&str>,
        window: Option<&str>,
        query: Option<&str>,
    ) -> Result<TargetRef> {
        let scope = make_scope_strict(session, window)?;
        match query {
            Some(q) => {
                let mut res = self
                    .resolve_targets_explicit(vec![TargetKind::Block], vec![q.to_string()], scope)
                    .await?;
                res.pop()
                    .ok_or_else(|| CliExitError::not_found("block target not found").into())
            }
            None => self.resolve_block(session, window, None).await,
        }
    }

    pub async fn resolve_session(&self, query: Option<&str>) -> Result<TargetRef> {
        // Universal Invariant I1: an explicitly passed `Some("")` or whitespace string
        // MUST reject with exit 2 instead of silently falling back to `default`!
        let mut res = match query {
            Some(q) => {
                self.resolve_targets_explicit(vec![TargetKind::Session], vec![q.to_string()], None)
                    .await?
            }
            None => {
                self.resolve_targets(vec![TargetKind::Session], vec![String::new()], None)
                    .await?
            }
        };
        res.pop()
            .ok_or_else(|| CliExitError::not_found("session target not found").into())
    }

    pub async fn resolve_window(
        &self,
        session: Option<&str>,
        query: Option<&str>,
    ) -> Result<TargetRef> {
        let scope = make_scope_strict(session, None)?;
        let mut res = match query {
            Some(q) => {
                self.resolve_targets_explicit(vec![TargetKind::Window], vec![q.to_string()], scope)
                    .await?
            }
            None => {
                self.resolve_targets(vec![TargetKind::Window], vec![String::new()], scope)
                    .await?
            }
        };
        res.pop()
            .ok_or_else(|| CliExitError::not_found("window target not found").into())
    }

    pub async fn resolve_block(
        &self,
        session: Option<&str>,
        window: Option<&str>,
        query: Option<&str>,
    ) -> Result<TargetRef> {
        let scope = make_scope_strict(session, window)?;
        let mut res = match query {
            Some(q) => {
                self.resolve_targets_explicit(vec![TargetKind::Block], vec![q.to_string()], scope)
                    .await?
            }
            None => {
                self.resolve_targets(vec![TargetKind::Block], vec![String::new()], scope)
                    .await?
            }
        };
        res.pop()
            .ok_or_else(|| CliExitError::not_found("block target not found").into())
    }

    pub async fn resolve_focus_target(
        &self,
        session: Option<&str>,
        window: Option<&str>,
        query: &str,
    ) -> Result<TargetRef> {
        // Daemon rule: `scope.window` is only allowed when `kinds` is `[block]`.
        let kinds = if window.is_some() {
            vec![TargetKind::Block]
        } else {
            vec![TargetKind::Block, TargetKind::Window]
        };
        let scope = make_scope_strict(session, window)?;
        let mut res = self
            .resolve_targets_explicit(kinds, vec![query.to_string()], scope)
            .await?;
        res.pop()
            .ok_or_else(|| CliExitError::not_found("block or window target not found").into())
    }

    pub async fn resolve_wait_target(
        &self,
        session: Option<&str>,
        window: Option<&str>,
        query: &str,
    ) -> Result<TargetRef> {
        // Daemon rules:
        // - `scope` is not allowed when `kinds` includes `session`.
        // - `scope.window` is only allowed when `kinds` is `[block]`.
        let kinds = if window.is_some() {
            vec![TargetKind::Block]
        } else if session.is_some() {
            vec![TargetKind::Block, TargetKind::Window]
        } else {
            vec![TargetKind::Block, TargetKind::Window, TargetKind::Session]
        };
        let scope = make_scope_strict(session, window)?;
        let mut res = self
            .resolve_targets_explicit(kinds, vec![query.to_string()], scope)
            .await?;
        res.pop()
            .ok_or_else(|| CliExitError::not_found("target not found").into())
    }

    pub async fn resolve_client(&self, query: Option<&str>) -> Result<TargetRef> {
        let mut res = match query {
            Some(q) => {
                self.resolve_targets_explicit(vec![TargetKind::Client], vec![q.to_string()], None)
                    .await?
            }
            None => {
                self.resolve_targets(vec![TargetKind::Client], vec![String::new()], None)
                    .await?
            }
        };
        res.pop()
            .ok_or_else(|| CliExitError::not_found("client target not found").into())
    }
}

/// Live WebSocket `kore.control.v2` connection (`hello`/`welcome`/`request`/`response`/`event`).
pub struct WsControlConn {
    sink: WsSink,
    stream: WsStream,
    timeout: Duration,
    next_req_id: u64,
    pending_events: VecDeque<EventFrame>,
    #[allow(dead_code)]
    pub welcome: ControlWelcome,
}

impl WsControlConn {
    pub async fn connect(client: &KoreClient) -> Result<Self> {
        let (mut sink, mut stream) = connect_ws(client, None).await?;
        let hello = ClientFrame::Hello(ControlHello {
            api_revision: Some(KORE_API_REVISION),
            api_min_revision: Some(KORE_API_MIN_REVISION),
            reconnect_token: None,
            last_seq: None,
            client: Some(ClientSelfInfo {
                kind: Some(ClientKind::Cli),
                platform: Some(current_platform()),
                name: Some("kore".to_string()),
                version: Some(APP_VERSION.to_string()),
                label: None,
                instance_id: None,
            }),
            features: Vec::new(),
            vt_abi: None,
        });
        let raw_hello = serde_json::to_string(&hello)?;
        sink.send(WsMsg::Text(raw_hello)).await.map_err(|e| {
            CliExitError::unreachable(format!("send control hello failed: {e}"))
        })?;

        let welcome = match tokio::time::timeout(client.timeout, stream.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) => {
                let frame: ServerFrame = serde_json::from_str(&txt).map_err(|e| {
                    CliExitError::unreachable(format!("invalid control welcome frame: {e}"))
                })?;
                match frame {
                    ServerFrame::Welcome(w) => w,
                    other => {
                        return Err(CliExitError::unreachable(format!(
                            "expected welcome frame, got {other:?}"
                        ))
                        .into());
                    }
                }
            }
            Ok(Some(Ok(WsMsg::Close(_)))) | Ok(None) => {
                return Err(CliExitError::unreachable("server closed before welcome").into());
            }
            Ok(Some(Err(e))) => {
                return Err(CliExitError::unreachable(format!("WS error before welcome: {e}")).into());
            }
            Ok(Some(Ok(_))) => {
                return Err(CliExitError::unreachable("unexpected binary frame before welcome").into());
            }
            Err(_) => {
                return Err(CliExitError::unreachable(format!(
                    "connecting to Kore server {} timed out after {:?}; increase --timeout",
                    client.base_url, client.timeout
                ))
                .into());
            }
        };

        Ok(Self {
            sink,
            stream,
            timeout: client.timeout,
            next_req_id: 0,
            pending_events: VecDeque::new(),
            welcome,
        })
    }

    /// Send a typed v2.1 WS `RequestFrame` and await its matching `ResponseFrame`,
    /// buffering any interleaved `EventFrame`s in order.
    pub async fn request<Req, Resp>(&mut self, method: &str, req: &Req) -> Result<Resp>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
    {
        let payload = serde_json::to_value(req)?;
        let val = self
            .request_raw(method, Some(payload), CliCommand::Api)
            .await?;
        serde_json::from_value(val)
            .map_err(|e| CliExitError::runtime(format!("decode WS {method} response: {e}")).into())
    }

    pub async fn request_raw(
        &mut self,
        method: &str,
        payload: Option<Value>,
        cmd: CliCommand,
    ) -> Result<Value> {
        self.next_req_id += 1;
        let id = format!("control-{}", self.next_req_id);
        let frame = ClientFrame::Request(RequestFrame {
            id: id.clone(),
            method: method.to_string(),
            payload,
        });
        let raw = serde_json::to_string(&frame)?;
        self.sink
            .send(WsMsg::Text(raw))
            .await
            .map_err(|e| CliExitError::unreachable(format!("server went away: {e}")))?;

        let deadline = tokio::time::Instant::now() + self.timeout;
        loop {
            let next = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .map_err(|_| {
                    CliExitError::unreachable(format!(
                        "request {method} timed out after {:?}",
                        self.timeout
                    ))
                })?;
            match next {
                Some(Ok(WsMsg::Text(txt))) => {
                    let Ok(sf) = serde_json::from_str::<ServerFrame>(&txt) else {
                        continue;
                    };
                    match sf {
                        ServerFrame::Event(ev) => {
                            self.pending_events.push_back(ev);
                        }
                        ServerFrame::Response(resp) if resp.id == id => {
                            if let Some(err) = resp.error {
                                return Err(rpc_error_to_cli(&id, &err, cmd));
                            }
                            return Ok(resp.payload.unwrap_or_else(|| json!({})));
                        }
                        ServerFrame::Response(_) | ServerFrame::Welcome(_) => {}
                    }
                }
                Some(Ok(WsMsg::Ping(p))) => {
                    let _ = self.sink.send(WsMsg::Pong(p)).await;
                }
                Some(Ok(WsMsg::Pong(_))) | Some(Ok(WsMsg::Binary(_))) | Some(Ok(WsMsg::Frame(_))) => {}
                Some(Ok(WsMsg::Close(_))) | None => {
                    return Err(CliExitError::unreachable(
                        "server went away: reading API control: EOF",
                    )
                    .into());
                }
                Some(Err(e)) => {
                    return Err(CliExitError::unreachable(format!(
                        "server went away: reading API control: {e}"
                    ))
                    .into());
                }
            }
        }
    }

    /// Receive the next `EventFrame` in arrival order (no request deadline).
    pub async fn next_event(&mut self) -> Result<EventFrame> {
        if let Some(ev) = self.pending_events.pop_front() {
            return Ok(ev);
        }
        loop {
            match self.stream.next().await {
                Some(Ok(WsMsg::Text(txt))) => {
                    let Ok(sf) = serde_json::from_str::<ServerFrame>(&txt) else {
                        continue;
                    };
                    if let ServerFrame::Event(ev) = sf {
                        return Ok(ev);
                    }
                }
                Some(Ok(WsMsg::Ping(p))) => {
                    let _ = self.sink.send(WsMsg::Pong(p)).await;
                }
                Some(Ok(WsMsg::Pong(_))) | Some(Ok(WsMsg::Binary(_))) | Some(Ok(WsMsg::Frame(_))) => {}
                Some(Ok(WsMsg::Close(_))) | None => {
                    return Err(CliExitError::unreachable(
                        "server went away: reading API control: EOF",
                    )
                    .into());
                }
                Some(Err(e)) => {
                    return Err(CliExitError::unreachable(format!(
                        "server went away: reading API control: {e}"
                    ))
                    .into());
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Validation & Q16 Error Mapping
// ---------------------------------------------------------------------------

/// CLI-side target check matching Rex (`check_cli_target`, exit 2 before any RPC).
pub fn validate_cli_target(query: &str) -> Result<()> {
    check_cli_target(query).map_err(|msg| CliExitError::usage(msg).into())
}

/// CLI-side label check matching Rex (at most 128 chars, no control chars -> exit 2).
pub fn validate_cli_label(label: &str) -> Result<()> {
    if label.trim().chars().count() > kore_proto::object_model::LABEL_MAX_CHARS {
        return Err(CliExitError::usage(format!(
            "label must be at most {} characters",
            kore_proto::object_model::LABEL_MAX_CHARS
        ))
        .into());
    }
    if label.chars().any(char::is_control) {
        return Err(CliExitError::usage("label contains a control character").into());
    }
    Ok(())
}

/// Map a structured `RpcError` to a Q16 `CliExitError`.
pub fn rpc_error_to_cli(req_id: &str, err: &RpcError, cmd: CliCommand) -> anyhow::Error {
    let code = CliFailure::Server {
        code: err.code,
        command: cmd,
    }
    .exit_code();
    let code_str = serde_json::to_value(err.code)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_else(|| "internal".into());
    CliExitError {
        code,
        message: format!(
            "stream response \"{req_id}\" failed: {} (status={} code={code_str})",
            err.message, err.status
        ),
    }
    .into()
}

/// Map a REST `POST /api/v2/call/:method` error to Q16 exit codes using `kore_proto::object_model`.
fn map_rest_rpc_error(err: anyhow::Error, cmd: CliCommand) -> anyhow::Error {
    if err.downcast_ref::<CliExitError>().is_some() {
        return err;
    }
    if let Some(he) = err.downcast_ref::<HttpStatusError>() {
        let parsed_code: Option<ErrorCode> = he.code.as_deref().map(|c| {
            serde_json::from_value::<ErrorCode>(Value::String(c.to_string()))
                .unwrap_or(ErrorCode::Internal)
        });
        let exit_code = match (he.status, he.code.as_deref(), parsed_code) {
            (401, _, _) => crate::exit::EXIT_UNREACHABLE,
            (403, Some("refused"), _) => crate::exit::EXIT_RUNTIME,
            (403, _, _) => crate::exit::EXIT_UNREACHABLE,
            (_, _, Some(ErrorCode::MethodNotFound)) if cmd == CliCommand::BlockCall => {
                crate::exit::EXIT_RUNTIME
            }
            (_, Some(code_str), _) => crate::exit::classify_error_code(code_str),
            (_, None, _) => crate::exit::classify_http_status(he.status),
        };
        let message = if let Some(ref code_str) = he.code {
            format!("{} (status={} code={code_str})", he.message, he.status)
        } else {
            he.message.clone()
        };
        return CliExitError {
            code: exit_code,
            message,
        }
        .into();
    }
    err
}

/// True if an error carries the v2.1 `not_supported` RPC error code.
pub fn is_not_supported_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}");
    msg.contains("code=not_supported")
}

fn make_scope_strict(session: Option<&str>, window: Option<&str>) -> Result<Option<TargetScope>> {
    if let Some(s) = session {
        check_explicit_cli_target(s).map_err(CliExitError::usage)?;
    }
    if let Some(w) = window {
        check_explicit_cli_target(w).map_err(CliExitError::usage)?;
    }
    let session = session.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let window = window.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if session.is_none() && window.is_none() {
        Ok(None)
    } else {
        Ok(Some(TargetScope { session, window }))
    }
}

fn kinds_noun(kinds: &[TargetKind]) -> &'static str {
    match kinds {
        [TargetKind::Session] => "session",
        [TargetKind::Window] => "window",
        [TargetKind::Block] => "block",
        [TargetKind::Client] => "client",
        [TargetKind::Block, TargetKind::Window] | [TargetKind::Window, TargetKind::Block] => {
            "block or window"
        }
        _ if kinds.len() >= 3 => "block, window, or session",
        _ => "target",
    }
}

fn format_not_found(kinds: &[TargetKind], res: &ResolveResult) -> String {
    let noun = kinds_noun(kinds);
    let q_disp = if res.query.is_empty() {
        "default".to_string()
    } else {
        format!("{:?}", res.query)
    };
    if let Some(ref reason) = res.reason {
        let reason = reason.trim();
        // The daemon's generic resolution reason repeats the prefix (`target not found`);
        // avoid rendering `block target "x" not found: target not found`.
        if !reason.is_empty() && reason != "target not found" {
            return format!("{noun} target {q_disp} not found: {reason}");
        }
    }
    format!("{noun} target {q_disp} not found")
}

fn candidate_id(c: &TargetRef) -> &str {
    c.block_id
        .as_ref()
        .map(|id| id.as_str())
        .or_else(|| c.window_id.as_ref().map(|id| id.as_str()))
        .or_else(|| c.session_id.as_ref().map(|id| id.as_str()))
        .or_else(|| c.client_id.as_ref().map(|id| id.as_str()))
        .unwrap_or("")
}

fn format_ambiguous(kinds: &[TargetKind], res: &ResolveResult) -> String {
    let noun = kinds_noun(kinds);
    let q_disp = if res.query.is_empty() {
        "default".to_string()
    } else {
        format!("{:?}", res.query)
    };
    let mut out = format!("{noun} target {q_disp} is ambiguous");
    let max_label = res
        .candidates
        .iter()
        .map(|c| c.label.len())
        .max()
        .unwrap_or(0);
    for c in &res.candidates {
        let sid = short_id(candidate_id(c));
        out.push_str(&format!("\n  {:<width$}  …{sid}", c.label, width = max_label));
    }
    out
}

// ---------------------------------------------------------------------------
// Formatting & Input Helpers
// ---------------------------------------------------------------------------

pub fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn current_platform() -> Platform {
    match std::env::consts::OS {
        "macos" => Platform::Macos,
        "ios" => Platform::Ios,
        "linux" => Platform::Linux,
        "windows" => Platform::Windows,
        "freebsd" => Platform::Freebsd,
        _ => Platform::Other,
    }
}

/// Format an entity ID as either 6-hex short ID or full `<kind>:<uuid>`.
pub fn format_id(id: &str, short: bool) -> String {
    if short {
        short_id(id)
    } else {
        id.to_string()
    }
}

/// Format a Rex-style aligned table separated by two spaces, trimming trailing
/// whitespace on every line. Always emits the header row even when `rows` is empty.
pub fn format_table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let ncols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(ncols) {
            let w = cell.chars().count();
            if w > widths[i] {
                widths[i] = w;
            }
        }
    }

    let mut out = String::new();
    let emit_line = |out: &mut String, cols: &[String]| {
        let mut line = String::new();
        for (i, cell) in cols.iter().enumerate().take(ncols) {
            if i > 0 {
                line.push_str("  ");
            }
            line.push_str(cell);
            if i + 1 < ncols {
                let pad = widths[i].saturating_sub(cell.chars().count());
                for _ in 0..pad {
                    line.push(' ');
                }
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    };

    let hdr_cells: Vec<String> = headers.iter().map(|s| (*s).to_string()).collect();
    emit_line(&mut out, &hdr_cells);
    for row in rows {
        emit_line(&mut out, row);
    }
    out
}

/// Format an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SSZ`) as a concise Rex age string (`6s ago`).
pub fn format_age_rfc3339(ts: &str) -> String {
    let Some(epoch) = parse_rfc3339_utc_secs(ts) else {
        return "-".into();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(epoch);
    let diff = now.saturating_sub(epoch);
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

fn parse_rfc3339_utc_secs(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Howard Hinnant's civil-from-days inverse.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let total = days * 86_400 + hour * 3600 + min * 60 + sec;
    u64::try_from(total).ok()
}

/// Read an inline JSON argument, `@path` from a file, or `-` from stdin.
/// Invalid JSON always returns exit 2 (`CliExitError::usage`).
pub fn read_json_arg(raw: &str) -> Result<Value> {
    let text = if raw == "-" {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CliExitError::runtime(format!("read stdin JSON: {e}")))?;
        buf
    } else if let Some(path) = raw.strip_prefix('@') {
        std::fs::read_to_string(path)
            .map_err(|e| CliExitError::runtime(format!("read {path}: {e}")))?
    } else {
        raw.to_string()
    };
    serde_json::from_str(&text)
        .map_err(|_| CliExitError::usage("invalid JSON in argument").into())
}

/// Print two-space indented JSON (matches Rex non-streaming `--json` commands).
pub fn print_json_pretty(val: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(val)?);
    Ok(())
}

/// Print 2-space indented JSON on a TTY, compact 1-line JSON when redirected
/// (matches Rex `api call` and `block call`).
pub fn print_json_tty_aware(val: &Value) -> Result<()> {
    if io::stdout().is_terminal() {
        println!("{}", serde_json::to_string_pretty(val)?);
    } else {
        println!("{}", serde_json::to_string(val)?);
    }
    Ok(())
}

/// Map a `reqwest` or transport failure cleanly when used directly.
#[allow(dead_code)]
pub fn unreachable_err(msg: impl Into<String>) -> anyhow::Error {
    anyhow!(CliExitError::unreachable(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{classify_error, EXIT_NOT_FOUND, EXIT_RUNTIME, EXIT_UNREACHABLE, EXIT_USAGE};

    #[test]
    fn table_formatting_aligns_and_prints_empty_header() {
        assert_eq!(format_table(&["LABEL", "ID"], &[]), "LABEL  ID\n");
        let rows = vec![
            vec!["alpha".into(), "70040d".into()],
            vec!["beta-long".into(), "836c4e".into()],
        ];
        assert_eq!(
            format_table(&["LABEL", "ID"], &rows),
            "LABEL      ID\nalpha      70040d\nbeta-long  836c4e\n"
        );
    }

    #[test]
    fn target_and_label_validation_match_rex_exit_2() {
        let e = validate_cli_target("bad\nquery").unwrap_err();
        assert_eq!(classify_error(&e), EXIT_USAGE);
        assert_eq!(e.to_string(), "target \"bad\\nquery\" contains a control character");

        let long_lbl = "a".repeat(129);
        let e2 = validate_cli_label(&long_lbl).unwrap_err();
        assert_eq!(classify_error(&e2), EXIT_USAGE);
        assert_eq!(e2.to_string(), "label must be at most 128 characters");
    }

    #[test]
    fn q16_rpc_error_mapping_distinguishes_api_vs_block_call() {
        let mnf = RpcError::new(ErrorCode::MethodNotFound, "no handler");
        assert_eq!(
            classify_error(&rpc_error_to_cli("control-1", &mnf, CliCommand::Api)),
            EXIT_NOT_FOUND
        );
        assert_eq!(
            classify_error(&rpc_error_to_cli("control-1", &mnf, CliCommand::BlockCall)),
            EXIT_RUNTIME
        );

        let br = RpcError::new(ErrorCode::BadRequest, "same block");
        assert_eq!(
            classify_error(&rpc_error_to_cli("control-2", &br, CliCommand::Api)),
            EXIT_RUNTIME
        );

        let unauth = RpcError::new(ErrorCode::Unauthorized, "bad token");
        assert_eq!(
            classify_error(&rpc_error_to_cli("control-3", &unauth, CliCommand::Api)),
            EXIT_UNREACHABLE
        );
    }

    #[test]
    fn not_found_reason_does_not_repeat_target_not_found() {
        let res = ResolveResult {
            query: "zz".into(),
            status: ResolveStatus::NotFound,
            target: None,
            candidates: vec![],
            reason: Some("target not found".into()),
        };
        assert_eq!(
            format_not_found(&[TargetKind::Block], &res),
            r#"block target "zz" not found"#
        );
        let res_reason = ResolveResult {
            query: "zz".into(),
            status: ResolveStatus::NotFound,
            target: None,
            candidates: vec![],
            reason: Some("several windows match".into()),
        };
        assert_eq!(
            format_not_found(&[TargetKind::Window], &res_reason),
            r#"window target "zz" not found: several windows match"#
        );
    }

    #[test]
    fn ambiguous_format_matches_rex_candidate_lines() {
        let res = ResolveResult {
            query: "dup".into(),
            status: ResolveStatus::Ambiguous,
            target: None,
            candidates: vec![
                TargetRef {
                    kind: TargetKind::Session,
                    label: "dup".into(),
                    session_id: Some("session:01a28d79-7709-7c7d-b56d-3d938e70040d".into()),
                    window_id: None,
                    block_id: None,
                    client_id: None,
                    ordinal: None,
                    location: None,
                },
                TargetRef {
                    kind: TargetKind::Session,
                    label: "dup".into(),
                    session_id: Some("session:01a28d79-7780-7cbe-bf19-4e97c1836c4e".into()),
                    window_id: None,
                    block_id: None,
                    client_id: None,
                    ordinal: None,
                    location: None,
                },
            ],
            reason: None,
        };
        let msg = format_ambiguous(&[TargetKind::Session], &res);
        assert_eq!(
            msg,
            "session target \"dup\" is ambiguous\n  dup  …70040d\n  dup  …836c4e"
        );
    }
}
