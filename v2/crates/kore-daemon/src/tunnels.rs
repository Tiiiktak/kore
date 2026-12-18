//! Real Tokio TCP port-forward manager (`TunnelManager`).
//!
//! Binds `127.0.0.1:<listen_port>` and forwards connections bidirectionally to
//! `<target_host>:<target_port>` via `tokio::io::copy_bidirectional` with live
//! `AtomicU64` byte counters and clean `AbortHandle` teardown on delete.

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use anyhow::{bail, Result};
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::AbortHandle;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::share_store::unix_now;

#[derive(Debug, Clone, Serialize)]
pub struct TunnelInfo {
    pub id: String,
    pub listen_port: u16,
    pub target_host: String,
    pub target_port: u16,
    pub node_ip: String,
    pub active: bool,
    pub bytes_tx: u64,
    pub bytes_rx: u64,
    pub created_at: u64,
}

struct TunnelEntry {
    id: String,
    listen_port: u16,
    target_host: String,
    target_port: u16,
    node_ip: String,
    active: Arc<AtomicBool>,
    bytes_tx: Arc<AtomicU64>,
    bytes_rx: Arc<AtomicU64>,
    created_at: u64,
    abort: AbortHandle,
    stop_tx: watch::Sender<bool>,
}

impl TunnelEntry {
    fn snapshot(&self) -> TunnelInfo {
        TunnelInfo {
            id: self.id.clone(),
            listen_port: self.listen_port,
            target_host: self.target_host.clone(),
            target_port: self.target_port,
            node_ip: self.node_ip.clone(),
            active: self.active.load(Ordering::Relaxed),
            bytes_tx: self.bytes_tx.load(Ordering::Relaxed),
            bytes_rx: self.bytes_rx.load(Ordering::Relaxed),
            created_at: self.created_at,
        }
    }
}

/// Thin `AsyncRead`/`AsyncWrite` wrapper around `TcpStream` that updates live
/// `bytes_tx` (inbound -> target) and `bytes_rx` (target -> inbound) counters.
struct CountingStream {
    inner: TcpStream,
    tx: Arc<AtomicU64>,
    rx: Arc<AtomicU64>,
}

impl AsyncRead for CountingStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let res = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &res {
            let n = buf.filled().len().saturating_sub(before);
            if n > 0 {
                self.tx.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        res
    }
}

impl AsyncWrite for CountingStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let res = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &res {
            if *n > 0 {
                self.rx.fetch_add(*n as u64, Ordering::Relaxed);
            }
        }
        res
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[derive(Clone, Default)]
pub struct TunnelManager {
    entries: Arc<Mutex<HashMap<String, TunnelEntry>>>,
}

impl TunnelManager {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn create(
        &self,
        listen_port: u16,
        target_host: String,
        target_port: u16,
        node_ip: String,
    ) -> Result<TunnelInfo> {
        let target_host = target_host.trim().to_string();
        if target_host.is_empty() || target_port == 0 {
            bail!("target_host and target_port are required");
        }

        let listener = TcpListener::bind(("127.0.0.1", listen_port)).await?;
        let actual_port = listener.local_addr()?.port();
        let id = format!("tun_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let active = Arc::new(AtomicBool::new(true));
        let bytes_tx = Arc::new(AtomicU64::new(0));
        let bytes_rx = Arc::new(AtomicU64::new(0));
        let created_at = unix_now();
        let (stop_tx, stop_rx) = watch::channel(false);

        let task_active = Arc::clone(&active);
        let task_tx = Arc::clone(&bytes_tx);
        let task_rx = Arc::clone(&bytes_rx);
        let task_host = target_host.clone();
        let task_id = id.clone();

        let join = tokio::spawn(async move {
            let mut stop_loop = stop_rx.clone();
            loop {
                tokio::select! {
                    _ = stop_loop.changed() => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((inbound, peer_addr)) => {
                                debug!(tunnel = %task_id, %peer_addr, target = %task_host, target_port, "tunnel accepted connection");
                                let tx = Arc::clone(&task_tx);
                                let rx = Arc::clone(&task_rx);
                                let dst_host = task_host.clone();
                                let mut conn_stop = stop_rx.clone();
                                tokio::spawn(async move {
                                    let Ok(mut outbound) = TcpStream::connect((dst_host.as_str(), target_port)).await else {
                                        return;
                                    };
                                    let mut counted = CountingStream { inner: inbound, tx, rx };
                                    tokio::select! {
                                        _ = conn_stop.changed() => {}
                                        _ = tokio::io::copy_bidirectional(&mut counted, &mut outbound) => {}
                                    }
                                });
                            }
                            Err(e) => {
                                warn!(tunnel = %task_id, error = %e, "tunnel accept error");
                                break;
                            }
                        }
                    }
                }
            }
            task_active.store(false, Ordering::Relaxed);
        });

        let entry = TunnelEntry {
            id: id.clone(),
            listen_port: actual_port,
            target_host,
            target_port,
            node_ip,
            active,
            bytes_tx,
            bytes_rx,
            created_at,
            abort: join.abort_handle(),
            stop_tx,
        };
        let info = entry.snapshot();
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, entry);
        Ok(info)
    }

    pub fn delete(&self, id: &str) -> bool {
        let removed = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        if let Some(entry) = removed {
            entry.active.store(false, Ordering::Relaxed);
            let _ = entry.stop_tx.send(true);
            entry.abort.abort();
            true
        } else {
            false
        }
    }

    pub fn list(&self) -> Vec<TunnelInfo> {
        let mut out: Vec<TunnelInfo> = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(TunnelEntry::snapshot)
            .collect();
        out.sort_by_key(|t| (t.created_at, t.listen_port));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn tcp_tunnel_forwards_data_counts_bytes_and_cleans_up() {
        // Echo upstream server
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_port = upstream.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = upstream.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if s.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let mgr = TunnelManager::new();
        let info = mgr
            .create(0, "127.0.0.1".into(), up_port, "127.0.0.1".into())
            .await
            .unwrap();
        assert!(info.active);
        assert!(info.listen_port > 0);

        // Send payload through tunnel and verify echo
        let mut cli = TcpStream::connect(("127.0.0.1", info.listen_port))
            .await
            .unwrap();
        cli.write_all(b"kore-tunnel-ping").await.unwrap();
        let mut reply = [0u8; 16];
        cli.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"kore-tunnel-ping");
        drop(cli);

        let listed = mgr.list();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].bytes_tx >= 16);
        assert!(listed[0].bytes_rx >= 16);

        assert!(mgr.delete(&info.id));
        assert!(mgr.list().is_empty());
    }
}
