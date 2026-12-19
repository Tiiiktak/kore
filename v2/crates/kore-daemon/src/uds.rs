//! Native `0600` Unix Domain Socket listener (`<runtime_dir>/daemon.sock`) with
//! OS peer-credential UID verification (`SO_PEERCRED` / `LOCAL_PEERCRED`).
//!
//! Serves Axum HTTP/1.1 + WebSocket upgrades directly over `UnixStream` via
//! `hyper` without TCP loopback re-entry, so the daemon can run local-only with
//! zero TCP ports bound and zero spoofable trust headers.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use anyhow::Result;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::Request;
use hyper_util::rt::TokioIo;
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use tower::Service;
use tracing::warn;

use crate::server::{build_uds_router, DaemonState};

/// Bind a `0600` local UDS socket inside a `0700` parent directory and serve
/// HTTP/1.1 + WebSocket requests natively after verifying peer UID matches our EUID.
pub async fn spawn_uds_listener(
    state: DaemonState,
    sock_path: PathBuf,
) -> Result<JoinHandle<()>> {
    if let Some(parent) = sock_path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path)?;
    std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

    let expected_uid = unsafe { libc::geteuid() };
    let app = build_uds_router(state);

    let handle = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((unix_stream, _)) => {
                    match unix_stream.peer_cred() {
                        Ok(cred) if cred.uid() == expected_uid => {}
                        Ok(cred) => {
                            warn!(
                                peer_uid = cred.uid(),
                                expected_uid,
                                "rejecting UDS connection from foreign UID"
                            );
                            continue;
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to read UDS peer_cred; rejecting connection");
                            continue;
                        }
                    }

                    let router = app.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(unix_stream);
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let mut app = router.clone();
                            async move { app.call(req).await }
                        });
                        if let Err(e) = hyper::server::conn::http1::Builder::new()
                            .serve_connection(io, svc)
                            .with_upgrades()
                            .await
                        {
                            let msg = e.to_string();
                            if !msg.contains("connection closed") {
                                warn!(error = %e, "native UDS HTTP/WS connection closed");
                            }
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
