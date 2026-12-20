//! OpenSSH local port / Unix socket tunnel transport for `ssh://` endpoints.
//!
//! Spawns system `ssh` with hardened non-interactive flags (`-N -T -o BatchMode=yes
//! -o ExitOnForwardFailure=yes -o ServerAliveInterval=15 -o ServerAliveCountMax=3`),
//! auto-discovers the remote user's default Kore UDS socket (`/tmp/kore-v2-$(id -u)/daemon.sock`)
//! when neither `?socket=` nor `?port=` is specified, supports TLS TCP tunneling
//! (`https://` + `--fp` pin), waits until the local ephemeral forward is connectable,
//! proxies all REST/WS traffic over it, and tears down cleanly when dropped.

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

const REMOTE_PROBE_SCRIPT: &str =
    r#"u=$(id -u); s="/tmp/kore-v2-$u/daemon.sock"; if [ -S "$s" ]; then printf 'unix:%s\n' "$s"; else printf 'tcp:8198\n'; fi"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalForwardBind {
    /// Local short ephemeral Unix domain socket forwarding to a remote Unix socket.
    Unix(PathBuf),
    /// Local ephemeral `127.0.0.1:<port>` TCP listener forwarding to remote `127.0.0.1:<remote_port>`.
    Tcp(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveredRemote {
    Unix(String),
    Tcp(u16),
}

fn default_ssh_bin() -> String {
    std::env::var("KORE_SSH_BIN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ssh".to_string())
}

/// Pure, deterministic OpenSSH probe argument builder for remote UDS/TCP auto-discovery.
pub fn build_ssh_probe_args(spec: &SshEndpoint, timeout: Duration) -> Vec<String> {
    let connect_secs = timeout.as_secs().clamp(1, 30);
    let mut args = vec![
        "-T".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        format!("ConnectTimeout={connect_secs}"),
    ];
    if let Some(port) = spec.ssh_port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    if let Some(ref identity) = spec.identity {
        args.push("-i".to_string());
        args.push(identity.clone());
    }
    args.push("--".to_string());
    args.push(spec.target_spec());
    args.push(REMOTE_PROBE_SCRIPT.to_string());
    args
}

/// Parse stdout returned by `REMOTE_PROBE_SCRIPT`.
pub fn parse_remote_probe_output(stdout: &str) -> Option<DiscoveredRemote> {
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(sock) = line.strip_prefix("unix:") {
            let s = sock.trim();
            if s.starts_with('/') && s.len() > 1 {
                return Some(DiscoveredRemote::Unix(s.to_string()));
            }
        }
        if let Some(port_str) = line.strip_prefix("tcp:") {
            if let Ok(p) = port_str.trim().parse::<u16>() {
                if p > 0 {
                    return Some(DiscoveredRemote::Tcp(p));
                }
            }
        }
    }
    None
}

fn probe_remote_daemon_with_bin(
    ssh_bin: &str,
    spec: &SshEndpoint,
    timeout: Duration,
) -> DiscoveredRemote {
    let args = build_ssh_probe_args(spec, timeout);
    let out = Command::new(ssh_bin)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    if let Ok(output) = out {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(found) = parse_remote_probe_output(&text) {
                return found;
            }
        }
    }
    DiscoveredRemote::Tcp(DEFAULT_REMOTE_DAEMON_PORT)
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
    pub fn establish(spec: &SshEndpoint, use_tls: bool, timeout: Duration) -> Result<Self> {
        let ssh_bin = default_ssh_bin();
        Self::establish_with_bin(&ssh_bin, spec, use_tls, timeout)
    }

    /// Establish an OpenSSH local tunnel using an explicit `ssh` binary path (used by E2E tests).
    pub fn establish_with_bin(
        ssh_bin: &str,
        spec: &SshEndpoint,
        use_tls: bool,
        timeout: Duration,
    ) -> Result<Self> {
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

        let effective_tls = use_tls || spec.tls || spec.tls_fingerprint.is_some();
        let mut effective_spec = spec.clone();

        // Auto-discover remote user's default UDS socket (`/tmp/kore-v2-$(id -u)/daemon.sock`)
        // when neither `?socket=`, `?port=`, nor TLS TCP mode was explicitly requested.
        if effective_spec.remote_socket.is_none()
            && effective_spec.remote_port.is_none()
            && !effective_tls
        {
            match probe_remote_daemon_with_bin(ssh_bin, &effective_spec, timeout.min(Duration::from_secs(5))) {
                DiscoveredRemote::Unix(sock) => {
                    effective_spec.remote_socket = Some(sock);
                }
                DiscoveredRemote::Tcp(port) => {
                    effective_spec.remote_port = Some(port);
                }
            }
        }

        let (bind, local_base_url, temp_socket) = if effective_spec.remote_socket.is_some() {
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
            let scheme = if effective_tls { "https" } else { "http" };
            (
                LocalForwardBind::Tcp(port),
                format!("{scheme}://127.0.0.1:{port}"),
                None,
            )
        };

        let err_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&stderr_log)
            .map_err(|e| CliExitError::runtime(format!("open SSH stderr log: {e}")))?;

        let args = build_ssh_args(&effective_spec, &bind);
        let child = Command::new(ssh_bin)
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
            KoreEndpointSpec::parse("ssh://studio.local?port=9198&tls=1").unwrap()
        else {
            panic!("expected ssh");
        };
        assert!(tcp_spec.tls);
        let tcp_args = build_ssh_args(&tcp_spec, &LocalForwardBind::Tcp(41234));
        assert!(!tcp_args.contains(&"StreamLocalBindUnlink=yes".to_string()));
        assert!(tcp_args
            .windows(2)
            .any(|w| w == ["-L", "127.0.0.1:41234:127.0.0.1:9198"]));
        assert_eq!(tcp_args.last().map(String::as_str), Some("studio.local"));
    }

    #[test]
    fn parses_remote_probe_output_for_uds_and_tcp() {
        assert_eq!(
            parse_remote_probe_output("unix:/tmp/kore-v2-501/daemon.sock\n"),
            Some(DiscoveredRemote::Unix("/tmp/kore-v2-501/daemon.sock".into()))
        );
        assert_eq!(
            parse_remote_probe_output("tcp:8198\n"),
            Some(DiscoveredRemote::Tcp(8198))
        );
        assert_eq!(parse_remote_probe_output("garbage"), None);
    }

    #[cfg(unix)]
    #[test]
    fn mock_ssh_e2e_verifies_uds_autodiscovery_and_tls_tcp_forwarding() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "kore-ssh-e2e-{}-{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let arg_log = dir.join("ssh_calls.log");
        let mock_ssh = dir.join("mock_ssh.py");

        // Python mock ssh that:
        // - on probe (no -N): prints `unix:/tmp/kore-v2-501/daemon.sock`
        // - on -L local_sock:remote_sock: binds local_sock and accepts connections
        // - on -L 127.0.0.1:local_port:127.0.0.1:remote_port: binds 127.0.0.1:local_port
        let py = format!(
            r#"#!/usr/bin/env python3
import os, socket, sys, time
args = sys.argv[1:]
with open({log:?}, "a") as f:
    f.write(" ".join(args) + "\n")
if "-N" not in args:
    print("unix:/tmp/kore-v2-501/daemon.sock", flush=True)
    sys.exit(0)
idx = args.index("-L")
spec = args[idx + 1]
if spec.startswith("127.0.0.1:"):
    parts = spec.split(":")
    lport = int(parts[1])
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", lport))
    s.listen(8)
    while True:
        try:
            conn, _ = s.accept()
            conn.close()
        except Exception:
            break
else:
    local_sock = spec.split(":", 1)[0]
    if os.path.exists(local_sock):
        os.unlink(local_sock)
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.bind(local_sock)
    s.listen(8)
    while True:
        try:
            conn, _ = s.accept()
            conn.close()
        except Exception:
            break
"#,
            log = arg_log.to_string_lossy()
        );
        std::fs::write(&mock_ssh, py).unwrap();
        std::fs::set_permissions(&mock_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 1. Bare `ssh://alice@devbox` auto-discovers remote UDS via probe and forwards UDS.
        let KoreEndpointSpec::Ssh(auto_spec) = KoreEndpointSpec::parse("ssh://alice@devbox").unwrap() else {
            panic!("expected ssh");
        };
        let guard_uds = SshTunnelGuard::establish_with_bin(
            mock_ssh.to_str().unwrap(),
            &auto_spec,
            false,
            Duration::from_secs(5),
        )
        .expect("UDS auto-discovered ssh tunnel");
        assert!(
            guard_uds.local_base_url.starts_with("unix://"),
            "expected unix:// local base URL, got {}",
            guard_uds.local_base_url
        );
        drop(guard_uds);

        // 2. TLS TCP forwarding (`ssh://alice@devbox?port=8198&tls=1`) produces `https://127.0.0.1:<port>`.
        let KoreEndpointSpec::Ssh(tls_spec) =
            KoreEndpointSpec::parse("ssh://alice@devbox?port=8198&tls=1").unwrap()
        else {
            panic!("expected ssh");
        };
        let guard_tls = SshTunnelGuard::establish_with_bin(
            mock_ssh.to_str().unwrap(),
            &tls_spec,
            true,
            Duration::from_secs(5),
        )
        .expect("TLS TCP ssh tunnel");
        assert!(
            guard_tls.local_base_url.starts_with("https://127.0.0.1:"),
            "expected https:// local base URL for TLS tunnel, got {}",
            guard_tls.local_base_url
        );
        drop(guard_tls);

        let logged = std::fs::read_to_string(&arg_log).unwrap();
        assert!(logged.contains("/tmp/kore-v2-501/daemon.sock"), "log:\n{logged}");
        assert!(logged.contains(":127.0.0.1:8198"), "log:\n{logged}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
