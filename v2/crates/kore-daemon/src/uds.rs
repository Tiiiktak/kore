//! Native `0600` Unix Domain Socket listener (`<runtime_dir>/daemon.sock`) with
//! OS peer-credential UID verification (`SO_PEERCRED` / `LOCAL_PEERCRED`).
//!
//! Serves Axum HTTP/1.1 + WebSocket upgrades directly over `UnixStream` via
//! `hyper` without TCP loopback re-entry, so the daemon can run local-only with
//! zero TCP ports bound and zero spoofable trust headers.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::Request;
use hyper_util::rt::TokioIo;
use kore_proto::fs_sec::{acquire_exclusive_lock, ensure_private_dir};
use tokio::net::UnixListener;
use tokio::task::JoinHandle;
use tower::Service;
use tracing::warn;

use crate::auth::UdsPeerCred;
use crate::server::{build_uds_router, DaemonState};

/// Bind a `0600` local UDS socket inside a verified `0700` parent directory,
/// holding a process-lifetime `flock` on `daemon.lock` so a second daemon can
/// never silently unlink a live socket, and serve HTTP/1.1 + WebSocket
/// requests natively after verifying peer UID matches our EUID.
pub async fn spawn_uds_listener(
    state: DaemonState,
    sock_path: PathBuf,
) -> Result<JoinHandle<()>> {
    spawn_uds_listener_with_lock(state, sock_path, None).await
}

/// Same as [`spawn_uds_listener`], accepting an already-acquired `daemon.lock`
/// file guard (acquired before `PtyManager::boot` so a second daemon never
/// reattaches to or evicts live shims before failing on the lock).
pub async fn spawn_uds_listener_with_lock(
    state: DaemonState,
    sock_path: PathBuf,
    existing_lock: Option<std::fs::File>,
) -> Result<JoinHandle<()>> {
    let lock_guard = if let Some(guard) = existing_lock {
        if let Some(parent) = sock_path.parent() {
            ensure_private_dir(parent)
                .with_context(|| format!("verify runtime directory {}", parent.display()))?;
        }
        Some(guard)
    } else if let Some(parent) = sock_path.parent() {
        ensure_private_dir(parent)
            .with_context(|| format!("verify runtime directory {}", parent.display()))?;
        let lock_path = parent.join("daemon.lock");
        Some(
            acquire_exclusive_lock(&lock_path)
                .with_context(|| format!("acquire daemon lock {}", lock_path.display()))?,
        )
    } else {
        None
    };

    if sock_path.exists() {
        if std::os::unix::net::UnixStream::connect(&sock_path).is_ok() {
            bail!("daemon already running at {}", sock_path.display());
        }
        std::fs::remove_file(&sock_path)
            .with_context(|| format!("remove stale socket {}", sock_path.display()))?;
    }
    let listener = UnixListener::bind(&sock_path)?;
    std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))?;

    let expected_uid = unsafe { libc::geteuid() };
    let app = build_uds_router(state);

    let handle = tokio::spawn(async move {
        // Keep the exclusive flock guard open for the entire lifetime of the listener.
        let _daemon_lock = lock_guard;
        loop {
            match listener.accept().await {
                Ok((unix_stream, _)) => {
                    let peer_cred = match unix_stream.peer_cred() {
                        Ok(cred) if cred.uid() == expected_uid => UdsPeerCred {
                            uid: cred.uid(),
                            gid: cred.gid(),
                            pid: cred.pid(),
                        },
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
                    };

                    let router = app.clone();
                    tokio::spawn(async move {
                        let io = TokioIo::new(unix_stream);
                        let svc = service_fn(move |mut req: Request<Incoming>| {
                            req.extensions_mut().insert(Some(peer_cred));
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
