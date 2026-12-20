//! OpenSSH local port / Unix socket tunnel transport for `ssh://` endpoints.
//!
//! Spawns system `ssh` with hardened non-interactive flags (`-N -T -o BatchMode=yes
//! -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3`),
//! waits until the local ephemeral forward is connectable, proxies all REST/WS traffic
//! over it, and tears down cleanly when dropped.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;
use kore_proto::endpoint::SshEndpoint;
use uuid::Uuid;

use crate::exit::CliExitError;

pub const DEFAULT_REMOTE_DAEMON_PORT: u16 = 8198;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalForwardBind {
    /// Local short ephemeral Unix domain socket forwarding to a remote Unix socket.
    Unix(PathBuf),
    /// Local ephemeral `127.0.0.1:<port>` TCP listener forwarding to remote `127.0.0.1:<remote_port>`.
    Tcp(u16),
}

/// Pure, deterministic OpenSSH argument builder for unit testing and execution.
pub fn build_ssh_args(spec: &SshEndpoint, bind: &LocalForwardBind) -> Vec<String> {
    let mut args = vec![
        "-N".to_string(),
        "-T".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ExitOnForwardFailure=yes".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
    ];

    if matches!(bind, LocalForwardBind::Unix(_)) {
        args.push("-o".to_string());
        args.push("StreamLocalBindUnlink=yes".to_string());
    }

    if let Some(port) = spec.ssh_port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    if let Some(ref identity) = spec.identity {
        args.push("-i".to_string());
        args.push(identity.clone());
    }

    let forward_arg = match (bind, &spec.remote_socket) {
        (LocalForwardBind::Unix(local_sock), Some(remote_sock)) => {
            format!("{}:{remote_sock}", local_sock.display())
        }
        (LocalForwardBind::Unix(local_sock), None) => {
            let rport = spec.remote_port.unwrap_or(DEFAULT_REMOTE_DAEMON_PORT);
            format!("{}:127.0.0.1:{rport}", local_sock.display())
        }
        (LocalForwardBind::Tcp(local_port), Some(remote_sock)) => {
            format!("127.0.0.1:{local_port}:{remote_sock}")
        }
        (LocalForwardBind::Tcp(local_port), None) => {
            let rport = spec.remote_port.unwrap_or(DEFAULT_REMOTE_DAEMON_PORT);
            format!("127.0.0.1:{local_port}:127.0.0.1:{rport}")
        }
    };
    args.push("-L".to_string());
    args.push(forward_arg);
    args.push("--".to_string());
    args.push(spec.target_spec());
    args
}

/// Active OpenSSH tunnel lifetime guard. Terminates `ssh` and cleans up ephemeral files on drop.
pub struct SshTunnelGuard {
    pub local_base_url: String,
    child: Mutex<Option<Child>>,
    temp_socket: Option<PathBuf>,
    stderr_log: PathBuf,
}

impl SshTunnelGuard {
    /// Establish an OpenSSH local tunnel for `spec` and wait until ready or `timeout`.
    pub fn establish(spec: &SshEndpoint, timeout: Duration) -> Result<Self> {
        let uid = {
            #[cfg(unix)]
            {
                unsafe { libc::geteuid() }
            }
            #[cfg(not(unix))]
            {
                0u32
            }
        };
        let tun_dir = PathBuf::from(format!("/tmp/kore-ssh-{uid}"));
        kore_proto::fs_sec::ensure_private_dir(&tun_dir)
            .map_err(|e| CliExitError::runtime(format!("prepare SSH tunnel dir {}: {e}", tun_dir.display())))?;

        let tag = &Uuid::new_v4().simple().to_string()[..10];
        let stderr_log = tun_dir.join(format!("ssh-{}-{tag}.err", std::process::id()));

        let (bind, local_base_url, temp_socket) = if spec.remote_socket.is_some() {
            let sock = tun_dir.join(format!("s-{tag}.sock"));
            let url = format!("unix://{}", sock.display());
            (LocalForwardBind::Unix(sock.clone()), url, Some(sock))
        } else {
            let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| {
                CliExitError::runtime(format!("allocate ephemeral local TCP port for SSH tunnel: {e}"))
            })?;
            let port = listener
                .local_addr()
                .map_err(|e| CliExitError::runtime(format!("inspect ephemeral TCP port: {e}")))?
                .port();
            drop(listener);
            (
                LocalForwardBind::Tcp(port),
                format!("http://127.0.0.1:{port}"),
                None,
            )
        };

        let err_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&stderr_log)
            .map_err(|e| CliExitError::runtime(format!("open SSH stderr log: {e}")))?;

        let args = build_ssh_args(spec, &bind);
        let child = Command::new("ssh")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(err_file))
            .spawn()
            .map_err(|e| {
                let _ = std::fs::remove_file(&stderr_log);
                CliExitError::unreachable(format!("spawn ssh for {}: {e}", spec.target_spec()))
            })?;

        let guard = Self {
            local_base_url,
            child: Mutex::new(Some(child)),
            temp_socket,
            stderr_log,
        };

        let deadline = Instant::now() + timeout;
        loop {
            if is_local_bind_ready(&bind) {
                return Ok(guard);
            }
            if let Ok(mut slot) = guard.child.lock() {
                if let Some(ref mut proc) = *slot {
                    if let Ok(Some(status)) = proc.try_wait() {
                        let detail = std::fs::read_to_string(&guard.stderr_log)
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        let msg = if detail.is_empty() {
                            format!("ssh tunnel to {} exited with {status}", spec.target_spec())
                        } else {
                            format!("ssh tunnel to {} failed ({status}): {detail}", spec.target_spec())
                        };
                        return Err(CliExitError::unreachable(msg).into());
                    }
                }
            }
            if Instant::now() >= deadline {
                let detail = std::fs::read_to_string(&guard.stderr_log)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let msg = if detail.is_empty() {
                    format!(
                        "timed out after {timeout:?} waiting for ssh tunnel to {}",
                        spec.target_spec()
                    )
                } else {
                    format!(
                        "timed out after {timeout:?} waiting for ssh tunnel to {}: {detail}",
                        spec.target_spec()
                    )
                };
                return Err(CliExitError::unreachable(msg).into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for SshTunnelGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.child.lock() {
            if let Some(mut proc) = slot.take() {
                let _ = proc.kill();
                let _ = proc.wait();
            }
        }
        if let Some(ref sock) = self.temp_socket {
            let _ = std::fs::remove_file(sock);
        }
        let _ = std::fs::remove_file(&self.stderr_log);
    }
}

fn is_local_bind_ready(bind: &LocalForwardBind) -> bool {
    match bind {
        LocalForwardBind::Unix(path) => {
            #[cfg(unix)]
            {
                std::os::unix::net::UnixStream::connect(path).is_ok()
            }
            #[cfg(not(unix))]
            {
                let _ = path;
                false
            }
        }
        LocalForwardBind::Tcp(port) => {
            std::net::TcpStream::connect(("127.0.0.1", *port)).is_ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::endpoint::KoreEndpointSpec;

    #[test]
    fn builds_hardened_ssh_args_for_uds_and_tcp_forwards() {
        let KoreEndpointSpec::Ssh(uds_spec) = KoreEndpointSpec::parse(
            "ssh://alice@192.0.2.10:2222?socket=%2Ftmp%2Fkore%2Fdaemon.sock&identity=%2Fkeys%2Fid_ed25519",
        )
        .unwrap() else {
            panic!("expected ssh");
        };
        let args = build_ssh_args(
            &uds_spec,
            &LocalForwardBind::Unix(PathBuf::from("/tmp/kore-ssh-501/s-1.sock")),
        );
        assert!(args.contains(&"-N".to_string()));
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"ExitOnForwardFailure=yes".to_string()));
        assert!(args.contains(&"ServerAliveInterval=15".to_string()));
        assert!(args.contains(&"StreamLocalBindUnlink=yes".to_string()));
        assert!(args.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(args.windows(2).any(|w| w == ["-i", "/keys/id_ed25519"]));
        assert!(args.windows(2).any(|w| w == ["-L", "/tmp/kore-ssh-501/s-1.sock:/tmp/kore/daemon.sock"]));
        assert_eq!(args.last().map(String::as_str), Some("alice@192.0.2.10"));

        let KoreEndpointSpec::Ssh(tcp_spec) =
            KoreEndpointSpec::parse("ssh://studio.local?port=9198").unwrap()
        else {
            panic!("expected ssh");
        };
        let tcp_args = build_ssh_args(&tcp_spec, &LocalForwardBind::Tcp(41234));
        assert!(!tcp_args.contains(&"StreamLocalBindUnlink=yes".to_string()));
        assert!(tcp_args
            .windows(2)
            .any(|w| w == ["-L", "127.0.0.1:41234:127.0.0.1:9198"]));
        assert_eq!(tcp_args.last().map(String::as_str), Some("studio.local"));
    }
}
