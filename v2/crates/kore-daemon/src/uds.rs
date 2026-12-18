//! Local `0600` Unix Domain Socket listener (`<runtime_dir>/daemon.sock`) bridging
//! HTTP/1.1 & WebSocket upgrades to the daemon's own TCP listener with an internal
//! per-process secret header so `IsLocalUds(true)` is injected securely in middleware.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener, UnixStream};
use tokio::task::JoinHandle;
use tracing::warn;

use crate::server::DaemonState;

const MAX_UDS_HDR_BYTES: usize = 64 * 1024;

/// Bind a `0600` local UDS socket (`<runtime_dir>/daemon.sock`) and bridge accepted
/// streams to `tcp_addr` with the daemon's in-memory `uds_secret` header injected.
pub async fn spawn_uds_listener(
    state: DaemonState,
    tcp_addr: SocketAddr,
    sock_path: PathBuf,
) -> Result<JoinHandle<()>> {
    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)?;
    std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

    let connect_addr = if tcp_addr.ip().is_unspecified() {
        match tcp_addr.ip() {
            IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), tcp_addr.port()),
            IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), tcp_addr.port()),
        }
    } else {
        tcp_addr
    };
    let secret = state.uds_secret.clone();

    let handle = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((unix_stream, _)) => {
                    let sec = secret.clone();
                    tokio::spawn(async move {
                        if let Err(e) = bridge_uds_conn(unix_stream, connect_addr, &sec).await {
                            warn!(error = %e, "UDS connection bridge closed");
                        }
                    });
                }
                Err(e) => {
                    warn!(error = %e, "UDS accept loop failed");
                    break;
                }
            }
        }
    });
    Ok(handle)
}

async fn bridge_uds_conn(
    mut unix: UnixStream,
    connect_addr: SocketAddr,
    uds_secret: &str,
) -> Result<()> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let hdr_end = loop {
        let n = unix.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_UDS_HDR_BYTES {
            anyhow::bail!("UDS HTTP header too large");
        }
    };

    let head_str = std::str::from_utf8(&buf[..hdr_end])?;
    let mut lines = head_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        return Ok(());
    };
    let hdr_lines: Vec<&str> = lines.collect();
    let is_upgrade = hdr_lines
        .iter()
        .any(|l| l.len() >= 8 && l[..8].eq_ignore_ascii_case("upgrade:"));

    let mut rebuilt = Vec::with_capacity(hdr_end + 128);
    rebuilt.extend_from_slice(req_line.as_bytes());
    rebuilt.extend_from_slice(b"\r\n");
    for line in hdr_lines {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("x-kore-local-uds:") {
            continue;
        }
        if !is_upgrade && lower.starts_with("connection:") {
            continue;
        }
        rebuilt.extend_from_slice(line.as_bytes());
        rebuilt.extend_from_slice(b"\r\n");
    }
    rebuilt.extend_from_slice(format!("X-Kore-Local-Uds: {uds_secret}\r\n").as_bytes());
    if !is_upgrade {
        rebuilt.extend_from_slice(b"Connection: close\r\n");
    }
    rebuilt.extend_from_slice(b"\r\n");

    let mut tcp = TcpStream::connect(connect_addr).await?;
    tcp.write_all(&rebuilt).await?;
    let body_start = hdr_end + 4;
    if body_start < buf.len() {
        tcp.write_all(&buf[body_start..]).await?;
    }
    let _ = tokio::io::copy_bidirectional(&mut unix, &mut tcp).await;
    Ok(())
}
