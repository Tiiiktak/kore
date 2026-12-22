//! One-time data-connection tickets (`data.connect`, `session.bootstrap`, `download_begin`,
//! `upload_begin`) and the `/ws/data?ticket=...` WebSocket data stream handler supporting
//! `rex.data.bytes.v1` for block raw I/O, file download/upload, and tunnel streaming.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use kore_proto::auth::generate_token;
use kore_proto::object_model::{BlockId, DataAccess, SessionId};
use kore_pty::BlockEvent;
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Mutex as AsyncMutex};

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
        access: DataAccess,
    },
    DownloadFile {
        session_id: SessionId,
        block_id: BlockId,
        data_ref_id: String,
        path: PathBuf,
        cwd: String,
        is_owner: bool,
        file_size: u64,
    },
    UploadFile {
        session_id: SessionId,
        block_id: BlockId,
        data_ref_id: String,
        dest_path: PathBuf,
        cwd: String,
        is_owner: bool,
        expected_size: u64,
        batch: Option<String>,
    },
    TunnelStream {
        session_id: SessionId,
        block_id: BlockId,
        target_host: String,
        target_port: u16,
    },
    TunnelDialUnix {
        session_id: SessionId,
        block_id: BlockId,
        socket_path: PathBuf,
    },
    TunnelAccept {
        session_id: SessionId,
        block_id: BlockId,
    },
}

pub enum IncomingTunnelStream {
    Tcp {
        stream: tokio::net::TcpStream,
        peer: String,
    },
    #[cfg(unix)]
    Unix {
        stream: tokio::net::UnixStream,
        peer: String,
    },
}

struct TunnelListenerEntry {
    listen_display: String,
    active_conns: Arc<AtomicU64>,
    incoming_rx: Arc<AsyncMutex<mpsc::Receiver<IncomingTunnelStream>>>,
    accept_task: tokio::task::JoinHandle<()>,
    cleanup_unix_socket: Option<PathBuf>,
}

impl Drop for TunnelListenerEntry {
    fn drop(&mut self) {
        self.accept_task.abort();
        if let Some(ref sock) = self.cleanup_unix_socket {
            let _ = std::fs::remove_file(sock);
        }
    }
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
    tunnel_listeners: Arc<Mutex<HashMap<String, TunnelListenerEntry>>>,
    tunnel_conns: Arc<Mutex<HashMap<String, Arc<AtomicU64>>>>,
}

impl DataTicketStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn block_conn_counter(&self, block_id: &str) -> Arc<AtomicU64> {
        let mut g = self.tunnel_conns.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            g.entry(block_id.to_string())
                .or_insert_with(|| Arc::new(AtomicU64::new(0))),
        )
    }

    pub fn block_conn_count(&self, block_id: &str) -> u64 {
        if let Some(entry) = self
            .tunnel_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(block_id)
        {
            return entry.active_conns.load(Ordering::Relaxed);
        }
        self.tunnel_conns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(block_id)
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub async fn start_tcp_tunnel_listener(
        &self,
        block_id: &str,
        bind_host: &str,
        port: u16,
    ) -> Result<String, String> {
        let host = match bind_host.trim() {
            "" => "127.0.0.1",
            "*" => "0.0.0.0",
            other => other,
        };
        let listener = tokio::net::TcpListener::bind((host, port))
            .await
            .map_err(|e| format!("bind remote tunnel {host}:{port}: {e}"))?;
        let local_addr = listener
            .local_addr()
            .map_err(|e| format!("inspect remote tunnel addr: {e}"))?;
        let listen_display = local_addr.to_string();
        let (tx, rx) = mpsc::channel::<IncomingTunnelStream>(64);
        let active_conns = Arc::new(AtomicU64::new(0));
        let accept_task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, peer)) => {
                        if tx
                            .send(IncomingTunnelStream::Tcp {
                                stream,
                                peer: peer.to_string(),
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        });
        let entry = TunnelListenerEntry {
            listen_display: listen_display.clone(),
            active_conns,
            incoming_rx: Arc::new(AsyncMutex::new(rx)),
            accept_task,
            cleanup_unix_socket: None,
        };
        self.tunnel_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(block_id.to_string(), entry);
        Ok(listen_display)
    }

    pub async fn start_unix_tunnel_listener(
        &self,
        runtime_dir: &Path,
        block_id: &str,
        raw_path: &str,
    ) -> Result<String, String> {
        #[cfg(not(unix))]
        {
            let _ = (runtime_dir, block_id, raw_path);
            return Err("Unix sockets are not supported on this platform".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, PermissionsExt};
            let expanded = expand_server_socket_path(raw_path)?;
            let resolved = validate_tunnel_unix_path(runtime_dir, &expanded)?;
            if let Some(parent) = resolved.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create parent dir {}: {e}", parent.display()))?;
            }
            // Re-validate canonical path after parent creation to prevent symlink races.
            let resolved = validate_tunnel_unix_path(runtime_dir, &resolved)?;
            if let Ok(meta) = std::fs::symlink_metadata(&resolved) {
                if meta.file_type().is_symlink() {
                    return Err(format!("refusing to bind unix socket through symlink: {}", resolved.display()));
                }
                if meta.file_type().is_socket() {
                    if std::os::unix::net::UnixStream::connect(&resolved).is_ok() {
                        return Err(format!("socket {} is already in use", resolved.display()));
                    }
                    let _ = std::fs::remove_file(&resolved);
                } else {
                    return Err(format!(
                        "path {} already exists and is not a socket",
                        resolved.display()
                    ));
                }
            }
            let listener = tokio::net::UnixListener::bind(&resolved)
                .map_err(|e| format!("bind remote unix socket {}: {e}", resolved.display()))?;
            let _ = std::fs::set_permissions(&resolved, std::fs::Permissions::from_mode(0o600));
            let listen_display = resolved.display().to_string();
            let (tx, rx) = mpsc::channel::<IncomingTunnelStream>(64);
            let active_conns = Arc::new(AtomicU64::new(0));
            let accept_task = tokio::spawn(async move {
                loop {
                    match listener.accept().await {
                        Ok((stream, _addr)) => {
                            if tx
                                .send(IncomingTunnelStream::Unix {
                                    stream,
                                    peer: "unix".into(),
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            });
            let entry = TunnelListenerEntry {
                listen_display: listen_display.clone(),
                active_conns,
                incoming_rx: Arc::new(AsyncMutex::new(rx)),
                accept_task,
                cleanup_unix_socket: Some(resolved),
            };
            self.tunnel_listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(block_id.to_string(), entry);
            Ok(listen_display)
        }
    }

    pub fn close_tunnel_listener(&self, block_id: &str) {
        self.tunnel_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(block_id);
        self.tunnel_conns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(block_id);
    }

    pub fn has_tunnel_listener(&self, block_id: &str) -> bool {
        self.tunnel_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(block_id)
    }

    pub fn tunnel_listener_info(&self, block_id: &str) -> Option<(String, u64)> {
        self.tunnel_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(block_id)
            .map(|e| (e.listen_display.clone(), e.active_conns.load(Ordering::Relaxed)))
    }

    fn take_listener_rx(
        &self,
        block_id: &str,
    ) -> Option<(
        Arc<AsyncMutex<mpsc::Receiver<IncomingTunnelStream>>>,
        Arc<AtomicU64>,
    )> {
        self.tunnel_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(block_id)
            .map(|e| (Arc::clone(&e.incoming_rx), Arc::clone(&e.active_conns)))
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
        DataTicketKind::BlockBytes {
            block_id, access, ..
        } => {
            handle_block_bytes_stream(st, block_id, access, socket).await;
        }
        DataTicketKind::DownloadFile {
            path,
            cwd,
            is_owner,
            ..
        } => {
            handle_download_stream(st, path, cwd, is_owner, socket).await;
        }
        DataTicketKind::UploadFile {
            dest_path,
            cwd,
            is_owner,
            expected_size,
            ..
        } => {
            handle_upload_stream(st, dest_path, cwd, is_owner, expected_size, socket).await;
        }
        DataTicketKind::TunnelStream {
            block_id,
            target_host,
            target_port,
            ..
        } => {
            let counter = st.data_tickets.block_conn_counter(block_id.as_str());
            handle_tunnel_stream(target_host, target_port, counter, socket).await;
        }
        DataTicketKind::TunnelDialUnix {
            block_id,
            socket_path,
            ..
        } => {
            let counter = st.data_tickets.block_conn_counter(block_id.as_str());
            handle_tunnel_unix_dial(st.runtime_dir.clone(), socket_path, counter, socket).await;
        }
        DataTicketKind::TunnelAccept { block_id, .. } => {
            handle_tunnel_accept(st, block_id, socket).await;
        }
    }
}

pub fn expand_server_socket_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("socket path must not be empty".into());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var("HOME")
            .map_err(|_| "cannot expand ~/ socket path: HOME is not set".to_string())?;
        return Ok(PathBuf::from(home).join(rest));
    }
    let p = Path::new(trimmed);
    if !p.is_absolute() {
        return Err(format!(
            "server socket path {trimmed:?} must be absolute or start with ~/"
        ));
    }
    Ok(p.to_path_buf())
}

/// Reject Unix socket tunnel targets that would escalate privilege into the
/// daemon's own `SO_PEERCRED`-trusted UDS (`<runtime_dir>/*`) or privileged host
/// container/system daemons. Walks up to the deepest existing ancestor so non-existent
/// parent directories and `..` traversal cannot bypass canonicalization.
pub fn validate_tunnel_unix_path(runtime_dir: &Path, socket_path: &Path) -> Result<PathBuf, String> {
    use std::path::Component;
    if socket_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "refusing unix socket path containing '..': {}",
            socket_path.display()
        ));
    }
    let canon_rt = std::fs::canonicalize(runtime_dir).unwrap_or_else(|_| runtime_dir.to_path_buf());
    let resolved = if socket_path.exists() {
        std::fs::canonicalize(socket_path)
            .map_err(|e| format!("canonicalize {}: {e}", socket_path.display()))?
    } else {
        // Walk up to the deepest existing ancestor, canonicalize it, and append validated normal components.
        let mut cur = socket_path;
        let mut suffix = Vec::new();
        while !cur.exists() {
            let Some(name) = cur.file_name() else {
                return Err(format!("cannot resolve unix socket path: {}", socket_path.display()));
            };
            suffix.push(name.to_os_string());
            let Some(parent) = cur.parent() else {
                return Err(format!("invalid unix socket parent: {}", socket_path.display()));
            };
            cur = parent;
        }
        let mut base = std::fs::canonicalize(cur)
            .map_err(|e| format!("canonicalize {}: {e}", cur.display()))?;
        for part in suffix.into_iter().rev() {
            if Path::new(&part)
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err("illegal unix socket path component".into());
            }
            base.push(part);
        }
        base
    };
    if resolved.starts_with(&canon_rt) {
        return Err(format!(
            "refusing to tunnel into daemon runtime directory: {}",
            resolved.display()
        ));
    }
    let s = resolved.to_string_lossy();
    let forbidden_prefixes = [
        "/var/run/docker.sock",
        "/run/docker.sock",
        "/run/containerd/",
        "/var/run/containerd/",
        "/var/run/dbus/",
        "/run/dbus/",
        "/run/systemd/",
        "/var/run/systemd/",
        "/run/podman/",
        "/var/run/podman/",
        "/run/crio/",
        "/run/libvirt/",
    ];
    if forbidden_prefixes.iter().any(|p| s.as_ref() == *p || s.starts_with(p)) {
        return Err(format!(
            "refusing to tunnel into privileged host socket: {}",
            resolved.display()
        ));
    }
    Ok(resolved)
}

async fn handle_block_bytes_stream(
    st: DaemonState,
    block_id: BlockId,
    access: DataAccess,
    socket: WebSocket,
) {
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
                        if !access.allows_input() {
                            break;
                        }
                        if !bin.is_empty() {
                            let _ = st.pty.write_input(block_id.as_str(), Bytes::from(bin));
                        }
                    }
                    Some(Ok(Message::Text(txt))) => {
                        if !access.allows_input() {
                            break;
                        }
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

async fn handle_download_stream(
    st: DaemonState,
    path: PathBuf,
    cwd: String,
    is_owner: bool,
    mut socket: WebSocket,
) {
    // Re-validate canonical path + runtime_dir at ticket-redemption time and open with
    // O_DIRECTORY | O_NOFOLLOW parent fd + openat(O_NOFOLLOW) to close the 60s TOCTOU window.
    let open_res = {
        let rdir = st.runtime_dir.clone();
        let path_s = path.to_string_lossy().to_string();
        tokio::task::spawn_blocking(move || -> anyhow::Result<std::fs::File> {
            let cwds = if cwd.trim().is_empty() {
                Vec::new()
            } else {
                vec![cwd]
            };
            let roots = crate::fs_api::collect_roots(&cwds, false);
            let vetted = crate::fs_api::resolve_safe_path_guarded(
                &path_s, &roots, &rdir, is_owner, true, false,
            )?;
            crate::fs_api::open_file_in_safe_dir_nofollow(&vetted, false)
        })
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")))
    };
    let mut file = match open_res {
        Ok(f) => tokio::fs::File::from_std(f),
        Err(e) => {
            let _ = socket
                .send(Message::Text(
                    json!({ "ok": false, "error": e.to_string() }).to_string(),
                ))
                .await;
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1008,
                    reason: Cow::Borrowed("open refused or failed"),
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

async fn handle_upload_stream(
    st: DaemonState,
    dest_path: PathBuf,
    cwd: String,
    is_owner: bool,
    expected_size: u64,
    mut socket: WebSocket,
) {
    // Re-validate canonical destination + parent dir at ticket redemption and open via
    // O_DIRECTORY | O_NOFOLLOW parent fd + openat(O_NOFOLLOW) to prevent 60s parent-symlink TOCTOU.
    let open_res = {
        let rdir = st.runtime_dir.clone();
        let dest_s = dest_path.to_string_lossy().to_string();
        tokio::task::spawn_blocking(move || -> anyhow::Result<std::fs::File> {
            let cwds = if cwd.trim().is_empty() {
                Vec::new()
            } else {
                vec![cwd]
            };
            let roots = crate::fs_api::collect_roots(&cwds, false);
            let vetted = crate::fs_api::resolve_safe_path_guarded(
                &dest_s, &roots, &rdir, is_owner, false, false,
            )?;
            if let Some(parent) = vetted.parent() {
                if !parent.exists() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            // Re-validate after mkdir so any newly created or swapped parent is verified.
            let vetted = crate::fs_api::resolve_safe_path_guarded(
                &vetted.to_string_lossy(),
                &roots,
                &rdir,
                is_owner,
                false,
                false,
            )?;
            crate::fs_api::open_file_in_safe_dir_nofollow(&vetted, true)
        })
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("{e}")))
    };
    let mut file = match open_res {
        Ok(f) => tokio::fs::File::from_std(f),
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

async fn bridge_io_and_ws<R, W>(mut rd: R, mut wr: W, socket: WebSocket)
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (mut ws_sink, mut ws_stream) = socket.split();

    let mut io_to_ws = tokio::spawn(async move {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_sink.send(Message::Binary(buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = ws_sink
            .send(Message::Close(Some(CloseFrame {
                code: 1000,
                reason: Cow::Borrowed("eof"),
            })))
            .await;
    });

    loop {
        tokio::select! {
            _ = &mut io_to_ws => break,
            msg = ws_stream.next() => {
                match msg {
                    Some(Ok(Message::Binary(bin))) => {
                        if wr.write_all(&bin).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    let _ = wr.shutdown().await;
    io_to_ws.abort();
}

async fn handle_tunnel_stream(
    target_host: String,
    target_port: u16,
    counter: Arc<AtomicU64>,
    socket: WebSocket,
) {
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
    counter.fetch_add(1, Ordering::Relaxed);
    let (tcp_rd, tcp_wr) = tcp.into_split();
    bridge_io_and_ws(tcp_rd, tcp_wr, socket).await;
    counter.fetch_sub(1, Ordering::Relaxed);
}

async fn handle_tunnel_unix_dial(
    runtime_dir: PathBuf,
    socket_path: PathBuf,
    counter: Arc<AtomicU64>,
    socket: WebSocket,
) {
    #[cfg(not(unix))]
    {
        let _ = (runtime_dir, socket_path, counter);
        let mut s = socket;
        let _ = s
            .send(Message::Close(Some(CloseFrame {
                code: 1011,
                reason: Cow::Borrowed("unix sockets unsupported"),
            })))
            .await;
    }
    #[cfg(unix)]
    {
        // Re-validate immediately before connect and reject symlinks to close the 60s TOCTOU window.
        let vetted = match validate_tunnel_unix_path(&runtime_dir, &socket_path) {
            Ok(p) => {
                if std::fs::symlink_metadata(&socket_path)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    Err("refusing to dial unix socket through symlink".to_string())
                } else {
                    Ok(p)
                }
            }
            Err(e) => Err(e),
        };
        let vetted = match vetted {
            Ok(p) => p,
            Err(_) => {
                let mut s = socket;
                let _ = s
                    .send(Message::Close(Some(CloseFrame {
                        code: 1008,
                        reason: Cow::Borrowed("unix target refused"),
                    })))
                    .await;
                return;
            }
        };
        let Ok(unix) = tokio::net::UnixStream::connect(&vetted).await else {
            let mut s = socket;
            let _ = s
                .send(Message::Close(Some(CloseFrame {
                    code: 1011,
                    reason: Cow::Borrowed("unix connect failed"),
                })))
                .await;
            return;
        };
        counter.fetch_add(1, Ordering::Relaxed);
        let (rd, wr) = unix.into_split();
        bridge_io_and_ws(rd, wr, socket).await;
        counter.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn handle_tunnel_accept(st: DaemonState, block_id: BlockId, mut socket: WebSocket) {
    let Some((rx_lock, counter)) = st.data_tickets.take_listener_rx(block_id.as_str()) else {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: 1008,
                reason: Cow::Borrowed("tunnel listener not found"),
            })))
            .await;
        return;
    };

    let incoming = {
        let mut rx = rx_lock.lock().await;
        tokio::select! {
            conn = rx.recv() => conn,
            ws_msg = socket.next() => {
                match ws_msg {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                    _ => {
                        // Continue waiting for an incoming tunnel connection unless the WS closed.
                        rx.recv().await
                    }
                }
            }
        }
    };

    let Some(conn) = incoming else {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: 1000,
                reason: Cow::Borrowed("tunnel closed"),
            })))
            .await;
        return;
    };

    match conn {
        IncomingTunnelStream::Tcp { stream, peer } => {
            if socket
                .send(Message::Text(
                    json!({ "accepted": true, "peer": peer }).to_string(),
                ))
                .await
                .is_err()
            {
                return;
            }
            counter.fetch_add(1, Ordering::Relaxed);
            let (rd, wr) = stream.into_split();
            bridge_io_and_ws(rd, wr, socket).await;
            counter.fetch_sub(1, Ordering::Relaxed);
        }
        #[cfg(unix)]
        IncomingTunnelStream::Unix { stream, peer } => {
            if socket
                .send(Message::Text(
                    json!({ "accepted": true, "peer": peer }).to_string(),
                ))
                .await
                .is_err()
            {
                return;
            }
            counter.fetch_add(1, Ordering::Relaxed);
            let (rd, wr) = stream.into_split();
            bridge_io_and_ws(rd, wr, socket).await;
            counter.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
