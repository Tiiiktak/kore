#![allow(dead_code)]
//! Unified WebSocket v2 client over TCP (`ws://`/`wss://`) and local UDS (`unix://`).
//!
//! Powers `kore attach` (raw TTY + `KORESNP1` viewport-first render + `Ctrl-]` detach),
//! `kore events` (`events_sub` JSONL stream), and `kore wait` / `kore run --wait`.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use kore_proto::model::{mode_bits, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::wire::{BinaryFrame, FrameType};
use serde_json::{json, Value};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMsg;
use tokio_tungstenite::{
    client_async, connect_async_tls_with_config, MaybeTlsStream, WebSocketStream,
};

use crate::client::{pct_encode, KoreClient};

type TcpWs = WebSocketStream<MaybeTlsStream<TcpStream>>;
type UdsWs = WebSocketStream<UnixStream>;

pub enum WsSink {
    Tcp(SplitSink<TcpWs, WsMsg>),
    Uds(SplitSink<UdsWs, WsMsg>),
}

pub enum WsStream {
    Tcp(SplitStream<TcpWs>),
    Uds(SplitStream<UdsWs>),
}

impl WsSink {
    pub async fn send(&mut self, msg: WsMsg) -> Result<()> {
        match self {
            Self::Tcp(s) => s.send(msg).await.map_err(Into::into),
            Self::Uds(s) => s.send(msg).await.map_err(Into::into),
        }
    }

    pub async fn send_json(&mut self, val: &Value) -> Result<()> {
        self.send(WsMsg::Text(serde_json::to_string(val)?)).await
    }
}

impl WsStream {
    pub async fn next(&mut self) -> Option<Result<WsMsg, tokio_tungstenite::tungstenite::Error>> {
        match self {
            Self::Tcp(s) => s.next().await,
            Self::Uds(s) => s.next().await,
        }
    }
}

/// Connect to unified `/ws` (or relay `/ws/client/{host_id}`) over TCP or local UDS.
/// Connection-phase timeouts and HTTP 401/403 handshake rejections always exit 4.
/// Security: carries Bearer token in `Authorization` header (never in URL query string,
/// and never over local UDS which authenticates via `SO_PEERCRED`).
pub async fn connect_ws(client: &KoreClient, relay_host: Option<&str>) -> Result<(WsSink, WsStream)> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue};

    if let Some(sock_path) = client.uds_path() {
        if relay_host.is_some() {
            return Err(crate::exit::CliExitError::usage(
                "--relay-host cannot be used with a local unix:// daemon socket",
            )
            .into());
        }
        let url = "ws://localhost/ws";
        let (ws, _) = tokio::time::timeout(client.timeout, async {
            let stream = UnixStream::connect(sock_path).await.map_err(|e| {
                let msg = if e.kind() == std::io::ErrorKind::NotFound && !client.autostart {
                    format!("no Kore server is running at {sock_path}, and autostart is disabled")
                } else {
                    format!("connect UDS {sock_path}: {e}")
                };
                anyhow::Error::from(crate::exit::CliExitError::unreachable(msg))
            })?;
            #[cfg(unix)]
            {
                let expected_uid = unsafe { libc::geteuid() };
                let cred = stream.peer_cred().map_err(|e| {
                    anyhow::Error::from(crate::exit::CliExitError::unreachable(format!(
                        "verify UDS peer credentials for {sock_path}: {e}"
                    )))
                })?;
                if cred.uid() != expected_uid {
                    return Err(crate::exit::CliExitError::unreachable(format!(
                        "refusing UDS {sock_path}: server uid {} does not match euid {expected_uid}",
                        cred.uid()
                    ))
                    .into());
                }
            }
            client_async(url, stream)
                .await
                .map_err(|e| anyhow::Error::from(crate::exit::CliExitError::unreachable(format!(
                    "WS handshake over UDS {sock_path}: {e}"
                ))))
        })
        .await
        .map_err(|_| {
            crate::exit::CliExitError::unreachable(format!("WS connect timed out ({sock_path})"))
        })??;
        let (sink, strm) = ws.split();
        return Ok((WsSink::Uds(sink), WsStream::Uds(strm)));
    }

    let ws_target = if let Some(hid) = relay_host {
        let ws_base = client
            .base_url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        format!("{ws_base}/ws/client/{}", pct_encode(hid))
    } else if let Some(ref relay_ws) = client.relay_ws_url {
        relay_ws.clone()
    } else {
        let ws_base = client
            .base_url
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        format!("{ws_base}/ws")
    };
    let mut req = ws_target
        .as_str()
        .into_client_request()
        .map_err(|e| crate::exit::CliExitError::runtime(format!("build WS request: {e}")))?;
    if !client.token.is_empty() {
        let hv = HeaderValue::from_str(&format!("Bearer {}", client.token))
            .map_err(|e| crate::exit::CliExitError::usage(format!("invalid bearer token: {e}")))?;
        req.headers_mut()
            .insert(HeaderName::from_static("authorization"), hv);
    }
    let ws_connector = crate::tls_client::build_ws_connector(client.tls_pin)?;
    let (ws, _) = tokio::time::timeout(
        client.timeout,
        connect_async_tls_with_config(req, None, false, ws_connector),
    )
    .await
    .map_err(|_| {
        crate::exit::CliExitError::unreachable(format!("connect WS timed out ({ws_target})"))
    })?
    .map_err(|e| {
        crate::exit::CliExitError::unreachable(format!("connect WS {ws_target}: {e}"))
    })?;
    let (sink, strm) = ws.split();
    Ok((WsSink::Tcp(sink), WsStream::Tcp(strm)))
}

/// Connect to a one-time `/ws/data?ticket=...` data stream over local UDS or TCP/TLS
/// (supporting `rex.data.bytes.v1` subprotocol negotiation and TLS certificate pinning).
pub async fn connect_data_ws(
    client: &KoreClient,
    ticket: &str,
    subprotocol: Option<&str>,
) -> Result<(WsSink, WsStream)> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue};

    let enc_ticket = pct_encode(ticket);
    if let Some(sock_path) = client.uds_path() {
        let url = format!("ws://localhost/ws/data?ticket={enc_ticket}");
        let mut req = url
            .as_str()
            .into_client_request()
            .map_err(|e| crate::exit::CliExitError::runtime(format!("build data WS request: {e}")))?;
        if let Some(proto) = subprotocol.filter(|s| !s.is_empty()) {
            if let Ok(val) = HeaderValue::from_str(proto) {
                req.headers_mut()
                    .insert(HeaderName::from_static("sec-websocket-protocol"), val);
            }
        }
        let (ws, _) = tokio::time::timeout(client.timeout, async {
            let stream = UnixStream::connect(sock_path).await.map_err(|e| {
                anyhow::Error::from(crate::exit::CliExitError::unreachable(format!(
                    "connect UDS {sock_path}: {e}"
                )))
            })?;
            #[cfg(unix)]
            {
                let expected_uid = unsafe { libc::geteuid() };
                let cred = stream.peer_cred().map_err(|e| {
                    anyhow::Error::from(crate::exit::CliExitError::unreachable(format!(
                        "verify UDS peer credentials for {sock_path}: {e}"
                    )))
                })?;
                if cred.uid() != expected_uid {
                    return Err(crate::exit::CliExitError::unreachable(format!(
                        "refusing UDS {sock_path}: server uid {} does not match euid {expected_uid}",
                        cred.uid()
                    ))
                    .into());
                }
            }
            client_async(req, stream).await.map_err(|e| {
                anyhow::Error::from(crate::exit::CliExitError::unreachable(format!(
                    "data WS handshake over UDS {sock_path}: {e}"
                )))
            })
        })
        .await
        .map_err(|_| {
            crate::exit::CliExitError::unreachable(format!("data WS connect timed out ({sock_path})"))
        })??;
        let (sink, strm) = ws.split();
        return Ok((WsSink::Uds(sink), WsStream::Uds(strm)));
    }

    let ws_base = client
        .base_url
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    let url = format!("{ws_base}/ws/data?ticket={enc_ticket}");
    let mut req = url
        .as_str()
        .into_client_request()
        .map_err(|e| crate::exit::CliExitError::runtime(format!("build data WS request: {e}")))?;
    if let Some(proto) = subprotocol.filter(|s| !s.is_empty()) {
        if let Ok(val) = HeaderValue::from_str(proto) {
            req.headers_mut()
                .insert(HeaderName::from_static("sec-websocket-protocol"), val);
        }
    }
    let ws_connector = crate::tls_client::build_ws_connector(client.tls_pin)?;
    let (ws, _) = tokio::time::timeout(
        client.timeout,
        connect_async_tls_with_config(req, None, false, ws_connector),
    )
    .await
    .map_err(|_| {
        crate::exit::CliExitError::unreachable(format!("data WS connect timed out ({ws_base})"))
    })?
    .map_err(|e| {
        crate::exit::CliExitError::unreachable(format!("connect data WS {ws_base}: {e}"))
    })?;
    let (sink, strm) = ws.split();
    Ok((WsSink::Tcp(sink), WsStream::Tcp(strm)))
}

/// Complete the mandatory v2.1 `/ws` `hello` -> `welcome` handshake for CLI clients.
async fn cli_ws_handshake(sink: &mut WsSink, stream: &mut WsStream) -> Result<Value> {
    sink.send_json(&json!({
        "t": "hello",
        "api_revision": kore_proto::object_model::KORE_API_REVISION,
        "api_min_revision": kore_proto::object_model::KORE_API_MIN_REVISION,
        "client": {
            "kind": "cli",
            "platform": std::env::consts::OS,
            "name": "kore-cli",
        }
    }))
    .await?;
    match tokio::time::timeout(Duration::from_secs(5), stream.next()).await {
        Ok(Some(Ok(WsMsg::Text(txt)))) => {
            let v: Value = serde_json::from_str(&txt)
                .map_err(|e| crate::exit::CliExitError::unreachable(format!("bad welcome JSON: {e}")))?;
            if v["t"].as_str() == Some("welcome") {
                Ok(v)
            } else {
                Err(crate::exit::CliExitError::unreachable(format!(
                    "expected welcome, got {}",
                    v["t"]
                ))
                .into())
            }
        }
        Ok(Some(Ok(WsMsg::Close(_)))) | Ok(None) => {
            Err(crate::exit::CliExitError::unreachable("server closed before welcome").into())
        }
        Ok(Some(Err(e))) => Err(crate::exit::CliExitError::unreachable(format!(
            "WS error before welcome: {e}"
        ))
        .into()),
        _ => Err(crate::exit::CliExitError::unreachable("timed out waiting for welcome").into()),
    }
}

fn decode_viewport(payload: &[u8]) -> Result<ViewportSnapshot> {
    if let Ok(vp) = ViewportSnapshot::from_bytes(payload) {
        return Ok(vp);
    }
    serde_json::from_slice::<ViewportSnapshot>(payload)
        .context("decode TERM_VIEWPORT (KORESNP1 or JSON)")
}

fn render_viewport(stdout: &mut io::Stdout, vp: &ViewportSnapshot) {
    let in_alt = (vp.mode_bits & mode_bits::ALT_SCREEN) != 0;
    let cur_vis = vp.cursor.visible || (vp.mode_bits & mode_bits::CURSOR_VISIBLE) != 0;
    let auto_wrap = (vp.mode_bits & mode_bits::AUTO_WRAP) != 0 || vp.mode_bits == 0;
    let bracketed_paste = (vp.mode_bits & mode_bits::BRACKETED_PASTE) != 0;
    let app_cursor = (vp.mode_bits & mode_bits::APP_CURSOR_KEYS) != 0;

    let _ = write!(stdout, "\x1b[?2026h");
    if in_alt {
        let _ = write!(stdout, "\x1b[?1049h");
    }
    let _ = write!(stdout, "\x1b[0m\x1b[2J\x1b[H{}\x1b[0m", vp.viewport_ansi);
    let _ = write!(stdout, "{}", if auto_wrap { "\x1b[?7h" } else { "\x1b[?7l" });
    if bracketed_paste {
        let _ = write!(stdout, "\x1b[?2004h");
    }
    if app_cursor {
        let _ = write!(stdout, "\x1b[?1h");
    }
    let _ = write!(
        stdout,
        "\x1b[{};{}H{}\x1b[?2026l",
        vp.cursor.y.saturating_add(1),
        vp.cursor.x.saturating_add(1),
        if cur_vis { "\x1b[?25h" } else { "\x1b[?25l" },
    );
    let _ = stdout.flush();
}

/// Interactive raw-mode terminal attach over unified WS v2 (`Ctrl-]` to detach).
pub async fn attach(
    client: &KoreClient,
    target: &str,
    node_ip: Option<&str>,
    relay_host: Option<&str>,
) -> Result<()> {
    crate::exit::validate_target(target)?;
    let (mut sink, mut stream) = connect_ws(client, relay_host).await?;
    let _welcome = cli_ws_handshake(&mut sink, &mut stream).await?;
    let eff_node = client.effective_node(node_ip).unwrap_or("");
    let _raw_guard = RawModeGuard::enter().ok();
    let init_size = terminal_size().unwrap_or_default();

    sink.send_json(&json!({
        "t": "sub",
        "id": target,
        "sub_id": 1u16,
        "node_ip": eff_node,
        "name": target,
        "since_seq": 0u64,
        "want_scrollback": false,
    }))
    .await?;

    sink.send_json(&json!({
        "t": "resize",
        "id": target,
        "cols": init_size.cols,
        "rows": init_size.rows,
        "pixel_w": init_size.pixel_w,
        "pixel_h": init_size.pixel_h,
    }))
    .await?;

    sink.send_json(&json!({ "t": "focus", "id": target })).await?;

    let (in_tx, mut in_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_r = Arc::clone(&stop);

    std::thread::spawn(move || {
        let mut stdin = io::stdin();
        let mut buf = [0u8; 1024];
        while !stop_r.load(Ordering::Relaxed) {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf[..n].contains(&0x1d) {
                        let _ = in_tx.send(Vec::new());
                        break;
                    }
                    if in_tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut sigwinch = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    let mut seq: u64 = 1;
    let mut stdout = io::stdout();
    let mut server_err: Option<String> = None;

    loop {
        tokio::select! {
            Some(bytes) = in_rx.recv() => {
                if bytes.is_empty() {
                    break; // Ctrl-] detach
                }
                let frame = BinaryFrame::new(FrameType::TermInput, 1, seq, bytes);
                seq += 1;
                if sink.send(WsMsg::Binary(frame.encode().to_vec())).await.is_err() {
                    break;
                }
            }
            _ = sigwinch.recv() => {
                if let Some(sz) = terminal_size() {
                    let payload = serde_json::to_vec(&json!({
                        "cols": sz.cols,
                        "rows": sz.rows,
                        "pixel_w": sz.pixel_w,
                        "pixel_h": sz.pixel_h,
                        "lease": "take",
                    }))?;
                    let frame = BinaryFrame::new(FrameType::TermResize, 1, 0, payload);
                    let _ = sink.send(WsMsg::Binary(frame.encode().to_vec())).await;
                }
            }
            next = stream.next() => {
                match next {
                    Some(Ok(WsMsg::Binary(raw))) => {
                        if let Ok(frame) = BinaryFrame::decode(&raw) {
                            match frame.ftype {
                                FrameType::TermViewport => {
                                    if let Ok(vp) = decode_viewport(&frame.payload) {
                                        render_viewport(&mut stdout, &vp);
                                    }
                                }
                                FrameType::TermData => {
                                    let _ = stdout.write_all(&frame.payload);
                                    let _ = stdout.flush();
                                }
                                FrameType::TermEvent => {
                                    if let Ok(v) = serde_json::from_slice::<Value>(&frame.payload) {
                                        let kind = v["type"].as_str().or_else(|| v["event"].as_str()).unwrap_or("");
                                        if kind == "child_exited" || kind == "exited" {
                                            break;
                                        }
                                    }
                                }
                                FrameType::PingPong => {
                                    let pong = BinaryFrame::new(FrameType::PingPong, frame.sub_id, frame.seq, frame.payload);
                                    let _ = sink.send(WsMsg::Binary(pong.encode().to_vec())).await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(WsMsg::Text(txt))) => {
                        if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                            if v["t"] == "err" {
                                let msg = v["error"].as_str().unwrap_or("server error").to_string();
                                server_err = Some(msg);
                                break;
                            }
                        }
                    }
                    Some(Ok(WsMsg::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    let _ = sink.send_json(&json!({ "t": "unsub", "id": target })).await;
    drop(_raw_guard);
    if let Some(msg) = server_err {
        return Err(crate::exit::CliExitError::runtime(msg).into());
    }
    let _ = write!(stdout, "\r\n[kore detached]\r\n");
    let _ = stdout.flush();
    Ok(())
}

/// Format one WS event JSON object as a concise human-readable line for `kore events`
/// without `--json`.
pub fn format_event_human(raw: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return raw.to_string();
    };
    let kind = v["t"]
        .as_str()
        .or_else(|| v["type"].as_str())
        .unwrap_or("event");
    match kind {
        "hello" => format!(
            "hello host={} boot={}",
            v["host_id"].as_str().unwrap_or("-"),
            v["boot_id"].as_str().unwrap_or("-")
        ),
        "roster" => {
            let n = v["data"]["sessions"]
                .as_array()
                .or_else(|| v["data"]["blocks"].as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            format!("roster blocks={n}")
        }
        "layout_tree" => format!(
            "layout_tree rev={} focused={}",
            v["tree"]["revision"].as_u64().unwrap_or(0),
            v["tree"]["focused_block"].as_str().unwrap_or("-")
        ),
        "activity" => {
            let n = v["records"].as_array().map(|a| a.len()).unwrap_or(0);
            format!("activity records={n}")
        }
        "child_exited" => format!("child_exited exit_code={}", v["exit_code"]),
        "program_status_changed" => format!(
            "program_status_changed id={} state={} app={}",
            v["id"].as_str().unwrap_or(""),
            v["record"]["state"].as_str().unwrap_or("-"),
            v["record"]["app"].as_str().unwrap_or("-")
        ),
        "program_status_removed" => format!(
            "program_status_removed reason={}",
            v["reason"].as_str().unwrap_or("-")
        ),
        other => {
            if let Some(id) = v["id"].as_str().filter(|s| !s.is_empty()) {
                format!("{other} id={id}")
            } else {
                other.to_string()
            }
        }
    }
}

/// Result of waiting for a terminal block child to exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitResult {
    /// Normalized CLI exit code (`0..=255`, or `1` when signal-terminated / unknown).
    pub exit_code: i32,
    /// Raw status reported by shim/daemon (`-WTERMSIG` on signal death, `-1` if unknown).
    pub raw_code: Option<i32>,
}

impl WaitResult {
    pub fn from_raw(raw_code: Option<i32>) -> Self {
        Self {
            exit_code: crate::exit::normalize_child_exit_code(raw_code),
            raw_code,
        }
    }

    /// Exit code reported in `--json` (`-1` when ended by a signal or unknown, matching Rex).
    pub fn json_exit_code(&self) -> i32 {
        match self.raw_code {
            Some(c) if c >= 0 => self.exit_code,
            _ => -1,
        }
    }

    /// Human-readable error text for non-zero / signal exit.
    pub fn error_message(&self) -> String {
        match self.raw_code {
            Some(c) if c < -1 => format!("terminated by signal {}", -c),
            Some(-1) | None => "exit status unavailable".into(),
            _ => format!("exit status {}", self.exit_code),
        }
    }
}

/// Wait until `block_id` in `session_id` exits on an already-attached v2.1 `WsControlConn`
/// (zero-race wait for `kore run --wait`, `kore split --wait`, and `kore wait`).
pub async fn wait_block_on_conn(
    conn: &mut crate::v21_rpc::WsControlConn,
    v21: &crate::v21_rpc::V21Client,
    session_id: &kore_proto::object_model::SessionId,
    block_id: &kore_proto::object_model::BlockId,
    timeout: Option<Duration>,
) -> Result<WaitResult> {
    use kore_proto::object_model::{BlockMethodRequest, Event, SessionEvent};

    // First check if the block already exited (or already closed while queued events exist).
    let proc_req = BlockMethodRequest {
        session_id: session_id.clone(),
        block_id: block_id.clone(),
        method: "process".into(),
        args: None,
        client_seq: None,
    };
    if let Ok(val) = v21
        .call_raw(
            "block.method",
            Some(&serde_json::to_value(&proc_req)?),
            kore_proto::object_model::CliCommand::BlockCall,
        )
        .await
    {
        if let Some(code) = val
            .get("last_exit")
            .and_then(|le| le.get("exit_code"))
            .and_then(Value::as_i64)
        {
            return Ok(WaitResult::from_raw(Some(code as i32)));
        }
    }

    let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
    let mut poll_tick = tokio::time::interval(Duration::from_secs(1));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        let timeout_fut = async {
            if let Some(dl) = deadline {
                tokio::time::sleep_until(dl).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = sigint.recv() => {
                return Err(crate::exit::CliExitError::interrupted(
                    format!("interrupted while waiting for '{}'", block_id)
                ).into());
            }
            _ = timeout_fut => {
                return Err(crate::exit::CliExitError::runtime(format!(
                    "wait timed out after {:?}: context deadline exceeded",
                    timeout.unwrap_or_default()
                ))
                .into());
            }
            _ = poll_tick.tick() => {
                match poll_block_state_v21(v21, session_id, block_id).await? {
                    PollBlockState::Running => {}
                    PollBlockState::Exited(raw_code) => {
                        return Ok(WaitResult::from_raw(raw_code));
                    }
                    PollBlockState::Missing => {
                        return Ok(WaitResult::from_raw(None));
                    }
                }
            }
            ev = conn.next_event() => {
                let ev = ev?;
                match ev.payload {
                    Event::SessionEvent(ref env) if &env.session_id == session_id => {
                        match env.event {
                            SessionEvent::BlockEvent(ref be)
                                if &be.block_id == block_id
                                    && (be.name == "child_exited" || be.name == "block_exited") =>
                            {
                                let raw_code = be
                                    .payload
                                    .get("exit_code")
                                    .and_then(Value::as_i64)
                                    .map(|c| c as i32);
                                return Ok(WaitResult::from_raw(raw_code));
                            }
                            SessionEvent::BlockClosed(ref br) if &br.block_id == block_id => {
                                return Ok(WaitResult::from_raw(None));
                            }
                            _ => {}
                        }
                    }
                    Event::SessionDestroyed(ref sd) if &sd.session_id == session_id => {
                        return Ok(WaitResult::from_raw(None));
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Wait until a v2.1 terminal block exits using pure REST polling (`block.method("process")`
/// + `session.describe_block`), used automatically when `-N/--node <peer>` proxies through
/// the local Hub (where the Hub's `/ws` does not host the remote peer's session).
pub async fn wait_block_rest_poll(
    v21: &crate::v21_rpc::V21Client,
    session_id: &kore_proto::object_model::SessionId,
    block_id: &kore_proto::object_model::BlockId,
    timeout: Option<Duration>,
) -> Result<WaitResult> {
    let deadline = timeout.map(|d| tokio::time::Instant::now() + d);
    let mut poll_tick = tokio::time::interval(Duration::from_millis(200));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        let timeout_fut = async {
            if let Some(dl) = deadline {
                tokio::time::sleep_until(dl).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = sigint.recv() => {
                return Err(crate::exit::CliExitError::interrupted(
                    format!("interrupted while waiting for '{}'", block_id)
                ).into());
            }
            _ = timeout_fut => {
                return Err(crate::exit::CliExitError::runtime(format!(
                    "wait timed out after {:?}: context deadline exceeded",
                    timeout.unwrap_or_default()
                ))
                .into());
            }
            _ = poll_tick.tick() => {
                match poll_block_state_v21(v21, session_id, block_id).await? {
                    PollBlockState::Running => {}
                    PollBlockState::Exited(raw_code) => {
                        return Ok(WaitResult::from_raw(raw_code));
                    }
                    PollBlockState::Missing => {
                        return Ok(WaitResult::from_raw(None));
                    }
                }
            }
        }
    }
}

/// Wait until a v2.1 terminal block exits using the v2.1 control WS event stream
/// (`session.attach` + `BlockEvent("child_exited")` / `BlockClosed`) with v2.1 RPC poll fallback,
/// or pure REST polling when targeting a cluster peer via `-N/--node`.
pub async fn wait_block_v21(
    v21: &crate::v21_rpc::V21Client,
    session_id: &kore_proto::object_model::SessionId,
    block_id: &kore_proto::object_model::BlockId,
    timeout: Option<Duration>,
) -> Result<WaitResult> {
    if v21.raw_client().default_node.is_some() {
        return wait_block_rest_poll(v21, session_id, block_id, timeout).await;
    }
    use kore_proto::object_model::{SessionAttachResponse, SessionRequest};
    let mut conn = v21.ws_connect().await?;
    let _attach: SessionAttachResponse = conn
        .request(
            "session.attach",
            &SessionRequest {
                session_id: session_id.clone(),
            },
        )
        .await?;
    wait_block_on_conn(&mut conn, v21, session_id, block_id, timeout).await
}

enum PollBlockState {
    Running,
    Exited(Option<i32>),
    Missing,
}

async fn poll_block_state_v21(
    v21: &crate::v21_rpc::V21Client,
    session_id: &kore_proto::object_model::SessionId,
    block_id: &kore_proto::object_model::BlockId,
) -> Result<PollBlockState> {
    use kore_proto::object_model::{BlockMethodRequest, BlockRequest};
    let proc_req = BlockMethodRequest {
        session_id: session_id.clone(),
        block_id: block_id.clone(),
        method: "process".into(),
        args: None,
        client_seq: None,
    };
    match v21
        .call_raw(
            "block.method",
            Some(&serde_json::to_value(&proc_req).unwrap_or_default()),
            kore_proto::object_model::CliCommand::BlockCall,
        )
        .await
    {
        Ok(val) => {
            if let Some(code) = val
                .get("last_exit")
                .and_then(|le| le.get("exit_code"))
                .and_then(Value::as_i64)
            {
                Ok(PollBlockState::Exited(Some(code as i32)))
            } else {
                Ok(PollBlockState::Running)
            }
        }
        Err(err) => {
            let exit_code = crate::exit::classify_error(&err);
            if exit_code == crate::exit::EXIT_UNREACHABLE {
                return Err(err);
            }
            // Confirm via `session.describe_block` whether the block still exists (e.g. non-terminal block).
            let desc_req = BlockRequest {
                session_id: session_id.clone(),
                block_id: block_id.clone(),
            };
            match v21
                .call_raw(
                    "session.describe_block",
                    Some(&serde_json::to_value(&desc_req).unwrap_or_default()),
                    kore_proto::object_model::CliCommand::Api,
                )
                .await
            {
                Ok(_) => Ok(PollBlockState::Running),
                Err(derr) => {
                    if crate::exit::classify_error(&derr) == crate::exit::EXIT_NOT_FOUND {
                        Ok(PollBlockState::Missing)
                    } else {
                        Err(derr)
                    }
                }
            }
        }
    }
}

fn terminal_size() -> Option<PaneSize> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) };
    if rc == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
        Some(PaneSize::clamped(ws.ws_col, ws.ws_row, ws.ws_xpixel, ws.ws_ypixel))
    } else {
        None
    }
}

struct RawModeGuard {
    orig: libc::termios,
}

impl RawModeGuard {
    fn enter() -> io::Result<Self> {
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut orig) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = orig;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { orig })
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        // Restore terminal modes (alt-screen, bracketed paste, app cursor keys, cursor visibility)
        // in addition to termios so detached shells are never left in broken terminal state.
        let mut stdout = io::stdout();
        let _ = write!(stdout, "\x1b[?1049l\x1b[?2004l\x1b[?1l\x1b[0m\x1b[?25h");
        let _ = stdout.flush();
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.orig);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::format_event_human;

    #[test]
    fn format_event_human_renders_non_json_summary() {
        let hello = r#"{"t":"hello","host_id":"node-1","boot_id":"boot-abc"}"#;
        assert_eq!(format_event_human(hello), "hello host=node-1 boot=boot-abc");
        let exited = r#"{"type":"child_exited","exit_code":0}"#;
        assert_eq!(format_event_human(exited), "child_exited exit_code=0");
        let raw = "not-json";
        assert_eq!(format_event_human(raw), "not-json");
    }
}
