//! One-time data-connection tickets (`data.connect`, `session.bootstrap`, `download_begin`,
//! `upload_begin`) and the `/ws/data?ticket=...` WebSocket data stream handler supporting
//! `rex.data.bytes.v1` for block raw I/O, file download/upload, and tunnel streaming.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_proto::auth::generate_token;
use kore_proto::object_model::{BlockId, SessionId};
use kore_pty::BlockEvent;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::server::DaemonState;

pub const DATA_TICKET_TTL_MS: u32 = 60_000;
pub const DATA_SUBPROTOCOL_BYTES_V1: &str = "rex.data.bytes.v1";
const MAX_ACTIVE_TICKETS: usize = 512;
const FILE_CHUNK_BYTES: usize = 64 * 1024;
const MAX_UPLOAD_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum DataTicketKind {
    BlockBytes {
        session_id: SessionId,
        block_id: BlockId,
        data_ref_id: String,
    },
    DownloadFile {
        session_id: SessionId,
        block_id: BlockId,
        data_ref_id: String,
        path: PathBuf,
        file_size: u64,
    },
    UploadFile {
        session_id: SessionId,
        block_id: BlockId,
        data_ref_id: String,
        dest_path: PathBuf,
        expected_size: u64,
        batch: Option<String>,
    },
    TunnelStream {
        session_id: SessionId,
        block_id: BlockId,
        target_host: String,
        target_port: u16,
    },
}

#[derive(Debug, Clone)]
pub struct DataTicketRecord {
    pub kind: DataTicketKind,
    pub subprotocol: Option<String>,
    pub expires_at: Instant,
}

#[derive(Clone, Default)]
pub struct DataTicketStore {
    tickets: Arc<Mutex<HashMap<String, DataTicketRecord>>>,
}

impl DataTicketStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mint(&self, kind: DataTicketKind, subprotocol: Option<String>) -> (String, u32) {
        let now = Instant::now();
        let expires_at = now + Duration::from_millis(u64::from(DATA_TICKET_TTL_MS));
        let ticket = format!("dt_{}", generate_token());
        let mut g = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, rec| rec.expires_at > now);
        if g.len() >= MAX_ACTIVE_TICKETS {
            if let Some(oldest) = g
                .iter()
                .min_by_key(|(_, rec)| rec.expires_at)
                .map(|(k, _)| k.clone())
            {
                g.remove(&oldest);
            }
        }
        g.insert(
            ticket.clone(),
            DataTicketRecord {
                kind,
                subprotocol,
                expires_at,
            },
        );
        (ticket, DATA_TICKET_TTL_MS)
    }

    pub fn redeem(&self, ticket: &str) -> Option<DataTicketRecord> {
        let trimmed = ticket.trim();
        if trimmed.is_empty() {
            return None;
        }
        let now = Instant::now();
        let mut g = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|_, rec| rec.expires_at > now);
        g.remove(trimmed)
    }
}

#[derive(Deserialize)]
pub struct DataWsQuery {
    #[serde(default)]
    ticket: Option<String>,
}

/// WebSocket upgrade endpoint `/ws/data?ticket=...` supporting `rex.data.bytes.v1`.
pub async fn ws_data_handler(
    ws: WebSocketUpgrade,
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(q): Query<DataWsQuery>,
) -> impl IntoResponse {
    let ticket = q.ticket.as_deref().or_else(|| {
        headers
            .get("x-kore-data-ticket")
            .and_then(|v| v.to_str().ok())
    });
    let Some(raw_ticket) = ticket else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(record) = st.data_tickets.redeem(raw_ticket) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };

    let want_proto = record
        .subprotocol
        .as_deref()
        .unwrap_or(DATA_SUBPROTOCOL_BYTES_V1);
    let client_offered = headers
        .get(axum::http::header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .any(|p| p == want_proto || p == DATA_SUBPROTOCOL_BYTES_V1)
        })
        .unwrap_or(false);

    let ws = if client_offered {
        ws.protocols([want_proto.to_string(), DATA_SUBPROTOCOL_BYTES_V1.to_string()])
    } else {
        ws
    };
    ws.max_message_size(4 * 1024 * 1024)
        .on_upgrade(move |socket| handle_data_ws(st, record, socket))
}

async fn handle_data_ws(st: DaemonState, record: DataTicketRecord, socket: WebSocket) {
    match record.kind {
        DataTicketKind::BlockBytes { block_id, .. } => {
            handle_block_bytes_stream(st, block_id, socket).await;
        }
        DataTicketKind::DownloadFile { path, .. } => {
            handle_download_stream(path, socket).await;
        }
        DataTicketKind::UploadFile {
            dest_path,
            expected_size,
            ..
        } => {
            handle_upload_stream(dest_path, expected_size, socket).await;
        }
        DataTicketKind::TunnelStream {
            target_host,
            target_port,
            ..
        } => {
            handle_tunnel_stream(target_host, target_port, socket).await;
        }
    }
}

async fn handle_block_bytes_stream(st: DaemonState, block_id: BlockId, socket: WebSocket) {
    let Ok(mut rx) = st.pty.subscribe_block_events(block_id.as_str()) else {
        let mut s = socket;
        let _ = s
            .send(Message::Close(Some(CloseFrame {
                code: 1008,
                reason: Cow::Borrowed("block not found"),
            })))
            .await;
        return;
    };
    let (mut sink, mut stream) = socket.split();
    let mut writer = tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(BlockEvent::Data { bytes, .. }) => {
                    if sink.send(Message::Binary(bytes.to_vec())).await.is_err() {
                        break;
                    }
                }
                Ok(BlockEvent::Exited { .. }) => {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame {
                            code: 1000,
                            reason: Cow::Borrowed("block exited"),
                        })))
                        .await;
                    break;
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    loop {
        tokio::select! {
            _ = &mut writer => break,
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Binary(bin))) => {
                        if !bin.is_empty() {
                            let _ = st.pty.write_input(block_id.as_str(), Bytes::from(bin));
                        }
                    }
                    Some(Ok(Message::Text(txt))) => {
                        if !txt.is_empty() {
                            let _ = st.pty.write_input(block_id.as_str(), Bytes::from(txt.into_bytes()));
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    writer.abort();
}

async fn handle_download_stream(path: PathBuf, mut socket: WebSocket) {
    let mut file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(e) => {
            let _ = socket
                .send(Message::Text(
                    json!({ "ok": false, "error": e.to_string() }).to_string(),
                ))
                .await;
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1011,
                    reason: Cow::Borrowed("open failed"),
                })))
                .await;
            return;
        }
    };
    let mut buf = vec![0u8; FILE_CHUNK_BYTES];
    let mut sent = 0u64;
    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                sent += n as u64;
                if socket.send(Message::Binary(buf[..n].to_vec())).await.is_err() {
                    return;
                }
            }
            Err(e) => {
                let _ = socket
                    .send(Message::Text(
                        json!({ "ok": false, "error": e.to_string() }).to_string(),
                    ))
                    .await;
                return;
            }
        }
    }
    let _ = socket
        .send(Message::Text(
            json!({ "ok": true, "eof": true, "bytes_sent": sent }).to_string(),
        ))
        .await;
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code: 1000,
            reason: Cow::Borrowed("ok"),
        })))
        .await;
}

async fn handle_upload_stream(dest_path: PathBuf, expected_size: u64, mut socket: WebSocket) {
    if let Some(parent) = dest_path.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let mut file = match tokio::fs::File::create(&dest_path).await {
        Ok(f) => f,
        Err(e) => {
            let _ = socket
                .send(Message::Text(
                    json!({ "ok": false, "error": e.to_string() }).to_string(),
                ))
                .await;
            return;
        }
    };
    let limit = if expected_size > 0 {
        expected_size.min(MAX_UPLOAD_BYTES)
    } else {
        MAX_UPLOAD_BYTES
    };
    let mut written = 0u64;
    while let Some(msg) = socket.next().await {
        match msg {
            Ok(Message::Binary(bin)) => {
                if written.saturating_add(bin.len() as u64) > limit {
                    let _ = socket
                        .send(Message::Text(
                            json!({ "ok": false, "error": "upload exceeds declared size limit" })
                                .to_string(),
                        ))
                        .await;
                    return;
                }
                if let Err(e) = file.write_all(&bin).await {
                    let _ = socket
                        .send(Message::Text(
                            json!({ "ok": false, "error": e.to_string() }).to_string(),
                        ))
                        .await;
                    return;
                }
                written += bin.len() as u64;
                if expected_size > 0 && written >= expected_size {
                    break;
                }
            }
            Ok(Message::Text(txt)) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                    if v.get("eof").and_then(|b| b.as_bool()) == Some(true) {
                        break;
                    }
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }
    let _ = file.flush().await;
    let _ = socket
        .send(Message::Text(
            json!({
                "ok": true,
                "path": dest_path.display().to_string(),
                "bytes_written": written,
            })
            .to_string(),
        ))
        .await;
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code: 1000,
            reason: Cow::Borrowed("ok"),
        })))
        .await;
}

async fn handle_tunnel_stream(target_host: String, target_port: u16, socket: WebSocket) {
    let Ok(tcp) = tokio::net::TcpStream::connect((target_host.as_str(), target_port)).await else {
        let mut s = socket;
        let _ = s
            .send(Message::Close(Some(CloseFrame {
                code: 1011,
                reason: Cow::Borrowed("connect failed"),
            })))
            .await;
        return;
    };
    let (mut tcp_rd, mut tcp_wr) = tcp.into_split();
    let (mut ws_sink, mut ws_stream) = socket.split();

    let mut tcp_to_ws = tokio::spawn(async move {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match tcp_rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_sink.send(Message::Binary(buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = ws_sink.close().await;
    });

    loop {
        tokio::select! {
            _ = &mut tcp_to_ws => break,
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Binary(bin))) => {
                        if tcp_wr.write_all(&bin).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    let _ = tcp_wr.shutdown().await;
    tcp_to_ws.abort();
}
