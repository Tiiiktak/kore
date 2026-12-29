//! Rex-parity `kore server` (`run`, `start`, `stop`, `status`, `reload`, `logs`,
//! `pairing`, `tailscale`, `apple`) and `kore login-server` commands.

use std::io::{self, BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, Args, Subcommand};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::exit::CliExitError;
use crate::hosts::default_runtime_dir;
use crate::v21_rpc::{print_json_pretty, V21Client};

#[derive(Subcommand, Debug)]
pub enum ServerAction {
    /// Run a foreground Kore server
    Run(ServerRunArgs),
    /// Start a persistent detached Kore server
    Start(ServerStartArgs),
    /// Stop the running Kore server
    Stop(ServerStopArgs),
    /// Show server status
    Status {
        /// Output server information as JSON
        #[arg(long)]
        json: bool,
    },
    /// Reload server configuration (`server.config_reload`)
    Reload {
        /// Output reload result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show detached server logs
    Logs {
        /// Follow appended log output until interrupted
        #[arg(long)]
        follow: bool,
        /// Read server logs below DIR
        #[arg(long = "state-dir", alias = "runtime-dir", value_name = "DIR")]
        state_dir: Option<PathBuf>,
        /// Show the newest N log lines
        #[arg(short = 'n', long = "lines", default_value_t = 200, value_name = "N")]
        lines: usize,
        /// Show the entire available detached log
        #[arg(long)]
        all: bool,
    },
    /// Manage device pairing (`status`, `open`, `confirm`, `reject`, `close`, `remove`)
    Pairing {
        #[command(subcommand)]
        action: Option<PairingAction>,
    },
    /// Manage the server's Tailscale node
    Tailscale {
        #[command(subcommand)]
        action: Option<TailscaleAction>,
        /// Output Tailscale status as JSON
        #[arg(long)]
        json: bool,
    },
    /// macOS privacy and file-access helpers (`privacy-status`, `grant-file-access`)
    Apple {
        #[command(subcommand)]
        action: Option<AppleAction>,
    },
}

#[derive(Args, Debug)]
pub struct ServerRunArgs {
    /// Optional TCP bind address (omitted = local UDS only)
    #[arg(long)]
    pub bind: Option<SocketAddr>,
    /// Listen endpoint (e.g. `unix:///path/daemon.sock` or `http://127.0.0.1:8198`)
    #[arg(long, value_name = "ENDPOINT")]
    pub listen: Option<String>,
    /// Enable HTTPS + WSS on --bind
    #[arg(long, env = "KORE_TLS", value_parser = clap::builder::BoolishValueParser::new())]
    pub tls: bool,
    /// Path to PEM TLS certificate chain
    #[arg(long = "tls-cert", env = "KORE_TLS_CERT")]
    pub tls_cert: Option<PathBuf>,
    /// Path to PEM TLS private key
    #[arg(long = "tls-key", env = "KORE_TLS_KEY")]
    pub tls_key: Option<PathBuf>,
    /// Extra Subject Alternative Name for auto-generated TLS cert (repeatable)
    #[arg(long = "tls-san")]
    pub tls_sans: Vec<String>,
    /// Allow plaintext HTTP/WS on a non-loopback --bind address
    #[arg(long, env = "KORE_ALLOW_PLAINTEXT", value_parser = clap::builder::BoolishValueParser::new())]
    pub allow_plaintext: bool,
    /// Allow running PTY shells as root (uid 0)
    #[arg(long, env = "KORE_ALLOW_ROOT", value_parser = clap::builder::BoolishValueParser::new())]
    pub allow_root: bool,
    /// Override daemon host ID
    #[arg(long, env = "KORE_HOST_ID")]
    pub host_id: Option<String>,
    /// Override daemon display label
    #[arg(long, env = "KORE_LABEL")]
    pub label: Option<String>,
    /// Store persistent server state and socket below DIR
    #[arg(long = "state-dir", alias = "runtime-dir", env = "KORE_RUNTIME_DIR", value_name = "DIR")]
    pub runtime_dir: Option<PathBuf>,
    /// Read the config file at PATH
    #[arg(long = "config", value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Outbound relay server URL
    #[arg(long, env = "KORE_RELAY_URL", hide_env_values = true)]
    pub relay: Option<String>,
    /// Outbound relay authentication token
    #[arg(long, env = "KORE_RELAY_TOKEN", hide_env_values = true)]
    pub relay_token: Option<String>,
    /// Optional SHA-256 TLS fingerprint pin for relay
    #[arg(long = "relay-fp", env = "KORE_RELAY_FP")]
    pub relay_fp: Option<String>,
    /// Static federation peer URL (repeatable)
    #[arg(long = "peer")]
    pub peers: Vec<String>,
    /// Federation cluster join URL
    #[arg(long = "join", env = "KORE_JOIN_URL", hide_env_values = true)]
    pub join: Option<String>,
}

#[derive(Args, Debug)]
pub struct ServerStartArgs {
    /// Optional TCP bind address
    #[arg(long)]
    pub bind: Option<SocketAddr>,
    /// Enable HTTPS + WSS on --bind
    #[arg(long)]
    pub tls: bool,
    /// Store persistent server state and socket below DIR
    #[arg(long = "state-dir", alias = "runtime-dir", env = "KORE_RUNTIME_DIR", value_name = "DIR")]
    pub runtime_dir: Option<PathBuf>,
    /// Pass environment variable NAME or NAME=VALUE to a new server (repeatable)
    #[arg(long = "env", value_name = "NAME")]
    pub env: Vec<String>,
    /// Output server information as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ServerStopArgs {
    /// Stop only if the server has no sessions and no other connected clients
    #[arg(long = "if-idle")]
    pub if_idle: bool,
    /// Delete the saved sessions once the server has stopped
    #[arg(long)]
    pub discard: bool,
    /// Find the saved sessions for --discard below DIR
    #[arg(long = "state-dir", alias = "runtime-dir", env = "KORE_RUNTIME_DIR", value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub enum PairingAction {
    /// Show device pairing status, pending requests, and paired devices
    Status {
        /// Output pairing status as JSON
        #[arg(long)]
        json: bool,
    },
    /// Open a 5-minute device pairing window and print its link
    Open {
        /// Override display name embedded in the pairing link
        #[arg(long)]
        name: Option<String>,
        /// Output pairing link and state as JSON
        #[arg(long)]
        json: bool,
    },
    /// Confirm a pending device pairing request
    Confirm {
        /// Pending device ID to confirm
        #[arg(value_name = "DEVICE_ID")]
        device_id: String,
        /// Output updated pairing state as JSON
        #[arg(long)]
        json: bool,
    },
    /// Reject a pending device pairing request
    Reject {
        /// Pending device ID to reject
        #[arg(value_name = "DEVICE_ID")]
        device_id: String,
        /// Output updated pairing state as JSON
        #[arg(long)]
        json: bool,
    },
    /// Close the active pairing window
    Close {
        /// Output updated pairing state as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove an already paired device by ID
    #[command(alias = "rm")]
    Remove {
        /// Paired device ID to revoke
        #[arg(value_name = "DEVICE_ID")]
        device_id: String,
        /// Output updated pairing state as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum TailscaleAction {
    /// Show Tailscale integration status
    Status {
        /// Output status as JSON
        #[arg(long)]
        json: bool,
    },
    /// Serve the API over the tailnet
    On {
        /// Output result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop serving the API over the tailnet
    Off {
        /// Output result as JSON
        #[arg(long)]
        json: bool,
    },
    /// Sign out of Tailscale and stop tailnet serving
    Logout,
    /// Request a Tailscale sign-in link
    Login,
    /// Rename the enabled Tailscale node
    Rename {
        /// New Tailscale device hostname
        #[arg(value_name = "NAME")]
        name: String,
    },
    /// Show a QR code to pair another device
    Pair,
}

#[derive(Subcommand, Debug)]
pub enum AppleAction {
    /// Inspect macOS file-access and privacy permission status
    #[command(name = "privacy-status")]
    PrivacyStatus {
        /// Output privacy status as JSON
        #[arg(long)]
        json: bool,
    },
    /// Open macOS Privacy & Security settings or verify access to PATH
    #[command(name = "grant-file-access")]
    GrantFileAccess {
        /// Optional path to test read access for before opening Privacy settings
        #[arg(value_name = "PATH")]
        path: Option<PathBuf>,
        /// Do not launch System Settings (report status only)
        #[arg(long = "no-open")]
        no_open: bool,
        /// Output result as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args, Debug)]
pub struct LoginServerArgs {
    /// Listen on the root-only Unix ENDPOINT (default: unix://RUNTIME-ROOT/login-server.sock)
    #[arg(long, value_name = "ENDPOINT")]
    pub listen: Option<String>,
    /// Also listen on unix or http ENDPOINT (repeatable)
    #[arg(long = "extra-listen", value_name = "ENDPOINT")]
    pub extra_listen: Vec<String>,
    /// Admit anonymous callers on plain TCP listeners
    #[arg(long = "allow-anonymous")]
    pub allow_anonymous: bool,
    /// Path to tailscaled LocalAPI socket
    #[arg(long = "tailscaled-socket", value_name = "PATH")]
    pub tailscaled_socket: Option<PathBuf>,
    /// Accounts mapping file path
    #[arg(long, value_name = "FILE")]
    pub accounts: Option<PathBuf>,
    /// Runtime root directory for sockets and state
    #[arg(long = "runtime-root", env = "KORE_RUNTIME_DIR", value_name = "DIR")]
    pub runtime_root: Option<PathBuf>,
    /// Enable PAM account checks (default true)
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set
    )]
    pub pam: bool,
    /// PAM service name
    #[arg(long = "pam-service", default_value = "kore-login-server", value_name = "NAME")]
    pub pam_service: String,
    /// Server log format (`text` or `json`)
    #[arg(long = "log-format", default_value = "text", value_name = "FORMAT")]
    pub log_format: String,
    /// [Kore-only] Ensure the local user server is running and bridge stdin/stdout to its Unix socket (SSH bootstrap mode)
    #[arg(long)]
    pub stdio: bool,
    /// [Kore-only] Ensure the local user server is running and print its Unix socket path
    #[arg(long = "print-socket")]
    pub print_socket: bool,
    /// [Kore-only] Ensure the local user server is running and exit 0
    #[arg(long = "ensure-running")]
    pub ensure_running: bool,
    /// Output bootstrap information as JSON
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// `kore server` handlers
// ---------------------------------------------------------------------------

pub fn cmd_server_start(args: ServerStartArgs, timeout: Duration) -> Result<()> {
    let rdir = args.runtime_dir.unwrap_or_else(default_runtime_dir);
    let sock_path = rdir.join("daemon.sock");

    #[cfg(unix)]
    let already_running = std::os::unix::net::UnixStream::connect(&sock_path).is_ok();
    #[cfg(not(unix))]
    let already_running = false;

    if already_running {
        if !args.env.is_empty() {
            let names: Vec<&str> = args
                .env
                .iter()
                .map(|e| e.split('=').next().unwrap_or(e.as_str()))
                .collect();
            eprintln!(
                "Warning: server is already running; could not apply --env ({})",
                names.join(", ")
            );
        }
        if args.json {
            print_json_pretty(&json!({
                "ok": true,
                "started": false,
                "already_running": true,
                "endpoint": format!("unix://{}", sock_path.display()),
                "runtime_dir": rdir.display().to_string(),
            }))?;
        } else {
            println!("Server is already running at unix://{}", sock_path.display());
        }
        return Ok(());
    }

    kore_proto::fs_sec::ensure_private_dir(&rdir)
        .map_err(|e| CliExitError::runtime(format!("prepare runtime dir {}: {e}", rdir.display())))?;
    let exe = std::env::current_exe()
        .map_err(|e| CliExitError::runtime(format!("resolve current executable: {e}")))?;

    let log_path = rdir.join("server.log");
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| CliExitError::runtime(format!("open server log {}: {e}", log_path.display())))?;
    let log_err = log_file
        .try_clone()
        .map_err(|e| CliExitError::runtime(format!("clone server log handle: {e}")))?;

    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon").arg("--runtime-dir").arg(&rdir);
    if let Some(bind) = args.bind {
        cmd.arg("--bind").arg(bind.to_string());
    }
    if args.tls {
        cmd.arg("--tls");
    }
    for pair in &args.env {
        if let Some((k, v)) = pair.split_once('=') {
            cmd.env(k, v);
        } else if let Ok(val) = std::env::var(pair) {
            cmd.env(pair, val);
        }
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log_file))
        .stderr(std::process::Stdio::from(log_err));

    #[cfg(unix)]
    {
        if std::env::var("KORE_ALLOW_ROOT")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        {
            cmd.arg("--allow-root");
        }
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| CliExitError::runtime(format!("spawn persistent kore server: {e}")))?;
    let pid = child.id();

    let deadline = std::time::Instant::now() + timeout;
    loop {
        #[cfg(unix)]
        if std::os::unix::net::UnixStream::connect(&sock_path).is_ok() {
            if args.json {
                print_json_pretty(&json!({
                    "ok": true,
                    "started": true,
                    "already_running": false,
                    "pid": pid,
                    "endpoint": format!("unix://{}", sock_path.display()),
                    "runtime_dir": rdir.display().to_string(),
                    "log": log_path.display().to_string(),
                }))?;
            } else {
                println!(
                    "Started Kore server (pid {pid}) at unix://{}",
                    sock_path.display()
                );
            }
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(CliExitError::runtime(format!(
                "kore server exited early with {status} (see {})",
                log_path.display()
            ))
            .into());
        }
        if std::time::Instant::now() >= deadline {
            return Err(CliExitError::unreachable(format!(
                "timed out after {timeout:?} waiting for kore server at {}",
                sock_path.display()
            ))
            .into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub async fn cmd_server_stop(
    v21: Option<&V21Client>,
    explicit_server: bool,
    args: ServerStopArgs,
) -> Result<()> {
    let rdir = args.state_dir.unwrap_or_else(default_runtime_dir);
    let Some(v21) = v21 else {
        if explicit_server {
            return Err(CliExitError::unreachable("cannot connect to specified Kore server").into());
        }
        if args.discard {
            discard_saved_state(&rdir)?;
        }
        println!("Server is not running.");
        return Ok(());
    };
    if args.discard
        && (v21.raw_client().uds_path().is_none() || v21.raw_client().default_node.is_some())
    {
        return Err(CliExitError::usage(
            "refusing --discard against a remote server or cluster node (it only applies to local state)",
        )
        .into());
    }
    let payload = if args.if_idle {
        json!({ "if_idle": true })
    } else {
        json!({})
    };
    let res = v21
        .call_raw("server.stop", Some(&payload), kore_proto::object_model::CliCommand::Api)
        .await;
    match res {
        Ok(_) => {
            if args.discard {
                // Give the server a brief moment to finish shutdown before removing saved state.
                tokio::time::sleep(Duration::from_millis(150)).await;
                discard_saved_state(&rdir)?;
            }
            Ok(())
        }
        Err(e) => {
            if args.if_idle && e.to_string().to_ascii_lowercase().contains("busy") {
                return Err(CliExitError::runtime(
                    "server is not idle (active sessions or blocks remain)",
                )
                .into());
            }
            Err(e)
        }
    }
}

fn discard_saved_state(rdir: &Path) -> Result<()> {
    for rel in ["state/object_model.json", "state/sessions.json", "checkpoints"] {
        let p = rdir.join(rel);
        if p.is_dir() {
            let _ = std::fs::remove_dir_all(&p);
        } else if p.is_file() {
            let _ = std::fs::remove_file(&p);
        }
    }
    Ok(())
}

pub async fn cmd_server_status(v21: &V21Client, json_out: bool) -> Result<()> {
    let status = v21
        .call_raw(
            "server.status",
            Some(&json!({})),
            kore_proto::object_model::CliCommand::Api,
        )
        .await?;
    if json_out {
        print_json_pretty(&status)?;
        return Ok(());
    }
    println!("pid:        {}", status["pid"].as_u64().unwrap_or(0));
    println!(
        "host:       {}",
        status["host_id"].as_str().unwrap_or("-")
    );
    println!(
        "instance:   {}",
        status["instance_id"].as_str().unwrap_or("-")
    );
    println!(
        "version:    {}",
        status["kore_version"]
            .as_str()
            .or_else(|| status["rex_version"].as_str())
            .unwrap_or(kore_proto::APP_VERSION)
    );
    println!(
        "api:        revision {}",
        status["api_revision"]
            .as_u64()
            .unwrap_or(u64::from(kore_proto::API_REVISION))
    );
    println!(
        "started:    {}",
        status["started_at"].as_str().unwrap_or("-")
    );
    println!(
        "sessions:   {}",
        status["session_count"].as_u64().unwrap_or(0)
    );
    if let Some(listeners) = status["listeners"].as_array() {
        for l in listeners {
            let ep = l["endpoint"].as_str().unwrap_or("");
            let kind = l["kind"].as_str().unwrap_or("");
            println!("listener:   {ep} ({kind})");
        }
    }
    if let Some(ts) = status.get("tailscale") {
        println!(
            "tailscale:  {}",
            ts["state"].as_str().unwrap_or("disabled")
        );
    }
    if let Some(pairing) = status.get("pairing") {
        let state = pairing["state"].as_str().unwrap_or("off");
        let open_until = pairing["open_until"].as_str();
        let devices = pairing["devices"].as_array().map(|a| a.len()).unwrap_or(0);
        println!(
            "pairing:    {} ({}{devices} paired device(s))",
            state,
            open_until
                .map(|t| format!("open until {t}, "))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub async fn cmd_server_reload(v21: &V21Client, json_out: bool) -> Result<()> {
    let resp = v21
        .call_raw(
            "server.config_reload",
            Some(&json!({})),
            kore_proto::object_model::CliCommand::Api,
        )
        .await?;
    let diags = resp["diagnostics"].as_array().cloned().unwrap_or_default();
    let has_err = diags
        .iter()
        .any(|d| d["severity"].as_str() == Some("error"));
    if json_out {
        print_json_pretty(&resp)?;
    } else {
        let gen = resp["generation"].as_u64().unwrap_or(0);
        println!("reloaded configuration (generation {gen})");
        for d in &diags {
            let sev = d["severity"].as_str().unwrap_or("info");
            let src = d["source"].as_str().unwrap_or("config");
            let msg = d["message"].as_str().unwrap_or("");
            eprintln!("{sev}: {src}: {msg}");
        }
    }
    if has_err {
        return Err(CliExitError::runtime("configuration reload reported errors").into());
    }
    Ok(())
}

pub async fn cmd_server_logs(
    state_dir: Option<PathBuf>,
    lines: usize,
    all: bool,
    follow: bool,
) -> Result<()> {
    let rdir = state_dir.unwrap_or_else(default_runtime_dir);
    let log_path = rdir.join("server.log");
    if !log_path.exists() {
        return Err(CliExitError::not_found(format!(
            "no detached server log found at {} (start with `kore server start`)",
            log_path.display()
        ))
        .into());
    }
    let content = std::fs::read_to_string(&log_path)
        .map_err(|e| CliExitError::runtime(format!("read {}: {e}", log_path.display())))?;
    let all_lines: Vec<&str> = content.lines().collect();
    let start = if all || all_lines.len() <= lines {
        0
    } else {
        all_lines.len() - lines
    };
    let mut stdout = io::stdout();
    for line in &all_lines[start..] {
        writeln!(stdout, "{line}")?;
    }
    stdout.flush()?;

    if !follow {
        return Ok(());
    }

    let mut offset = content.len() as u64;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        tokio::select! {
            _ = sigint.recv() => return Ok(()),
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                if let Ok(file) = std::fs::File::open(&log_path) {
                    if let Ok(meta) = file.metadata() {
                        if meta.len() < offset {
                            offset = 0; // log rotated/truncated
                        }
                        if meta.len() > offset {
                            use std::io::Seek;
                            let mut reader = io::BufReader::new(file);
                            let _ = reader.seek(io::SeekFrom::Start(offset));
                            let mut line = String::new();
                            while let Ok(n) = reader.read_line(&mut line) {
                                if n == 0 {
                                    break;
                                }
                                offset += n as u64;
                                let _ = write!(stdout, "{line}");
                                line.clear();
                            }
                            let _ = stdout.flush();
                        }
                    }
                }
            }
        }
    }
}

pub async fn cmd_server_pairing(v21: &V21Client, action: PairingAction) -> Result<()> {
    match action {
        PairingAction::Status { json } => {
            let status = v21
                .call_raw(
                    "server.status",
                    Some(&json!({})),
                    kore_proto::object_model::CliCommand::Api,
                )
                .await?;
            let pairing = status
                .get("pairing")
                .cloned()
                .unwrap_or_else(|| json!({ "open": false, "devices": [] }));
            if json {
                print_json_pretty(&pairing)?;
            } else {
                print_pairing_human(&pairing, None);
            }
            Ok(())
        }
        PairingAction::Open { name, json } => {
            let mut body = json!({});
            if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
                body["name"] = json!(n);
            }
            let resp = v21
                .call_raw(
                    "server.pairing.open",
                    Some(&body),
                    kore_proto::object_model::CliCommand::Api,
                )
                .await?;
            if json {
                print_json_pretty(&resp)?;
            } else {
                print_pairing_human(&resp["pairing"], resp["link"].as_str());
            }
            Ok(())
        }
        PairingAction::Confirm { device_id, json } => {
            let resp = v21
                .call_raw(
                    "server.pairing.confirm",
                    Some(&json!({ "device_id": device_id })),
                    kore_proto::object_model::CliCommand::Api,
                )
                .await?;
            if json {
                print_json_pretty(&resp)?;
            } else {
                println!("Confirmed device {device_id}.");
                print_pairing_human(&resp["pairing"], None);
            }
            Ok(())
        }
        PairingAction::Reject { device_id, json } => {
            let resp = v21
                .call_raw(
                    "server.pairing.reject",
                    Some(&json!({ "device_id": device_id })),
                    kore_proto::object_model::CliCommand::Api,
                )
                .await?;
            if json {
                print_json_pretty(&resp)?;
            } else {
                println!("Rejected device {device_id}.");
                print_pairing_human(&resp["pairing"], None);
            }
            Ok(())
        }
        PairingAction::Close { json } => {
            let resp = v21
                .call_raw(
                    "server.pairing.close",
                    Some(&json!({})),
                    kore_proto::object_model::CliCommand::Api,
                )
                .await?;
            if json {
                print_json_pretty(&resp)?;
            } else {
                println!("Closed pairing window.");
                print_pairing_human(&resp["pairing"], None);
            }
            Ok(())
        }
        PairingAction::Remove { device_id, json } => {
            let resp = v21
                .call_raw(
                    "server.pairing.remove",
                    Some(&json!({ "device_id": device_id })),
                    kore_proto::object_model::CliCommand::Api,
                )
                .await?;
            if json {
                print_json_pretty(&resp)?;
            } else {
                println!("Removed paired device {device_id}.");
                print_pairing_human(&resp["pairing"], None);
            }
            Ok(())
        }
    }
}

fn print_pairing_human(pairing: &Value, link: Option<&str>) {
    let state = pairing["state"].as_str().unwrap_or("off");
    let open_until = pairing["open_until"].as_str().filter(|s| !s.is_empty());
    println!(
        "window:   {} (state={state})",
        if open_until.is_some() { "open" } else { "closed" }
    );
    if let Some(l) = link.filter(|s| !s.is_empty()) {
        println!("link:     {l}");
    }
    if let Some(exp) = open_until {
        println!("expires:  {exp}");
    }
    if let Some(pending) = pairing.get("request").filter(|v| v.is_object()) {
        println!(
            "pending:  {} (name={}, code={})",
            pending["device_id"].as_str().unwrap_or("-"),
            pending["name"].as_str().unwrap_or("-"),
            pending["code"].as_str().unwrap_or("-"),
        );
    }
    let devices = pairing["devices"].as_array().cloned().unwrap_or_default();
    if devices.is_empty() {
        println!("devices:  (none)");
    } else {
        println!("devices:  {}", devices.len());
        for d in &devices {
            println!(
                "  - {} ({})",
                d["id"]
                    .as_str()
                    .or_else(|| d["device_id"].as_str())
                    .unwrap_or("-"),
                d["name"].as_str().unwrap_or("-")
            );
        }
    }
}

pub async fn cmd_server_tailscale(
    v21: Option<&V21Client>,
    action: Option<TailscaleAction>,
    bare_json: bool,
) -> Result<()> {
    let ts_status = if let Some(c) = v21 {
        c.call_raw(
            "server.status",
            Some(&json!({})),
            kore_proto::object_model::CliCommand::Api,
        )
        .await
        .ok()
        .and_then(|v| v.get("tailscale").cloned())
        .unwrap_or_else(|| json!({ "state": "disabled", "allow_tailnet_members": false }))
    } else {
        json!({ "state": "disabled", "allow_tailnet_members": false })
    };

    let (json_out, is_mutating) = match action {
        None => (bare_json, false),
        Some(TailscaleAction::Status { json }) => (json || bare_json, false),
        Some(TailscaleAction::On { json }) | Some(TailscaleAction::Off { json }) => {
            (json || bare_json, true)
        }
        Some(_) => (bare_json, true),
    };

    if is_mutating {
        return Err(CliExitError::runtime(
            "embedded Tailscale tsnet control is not supported in Kore; use ssh://, https:// (--tls), mosh://, or kore-relay",
        )
        .into());
    }

    if json_out {
        print_json_pretty(&json!({
            "tailscale": ts_status,
            "note": "Embedded tsnet is disabled in Kore; use ssh://, https:// with --tls, or kore-relay for remote access.",
        }))?;
        return Ok(());
    }

    let state = ts_status["state"].as_str().unwrap_or("disabled");
    println!("tailscale: {state}");
    if state == "disabled" {
        println!(
            "Note: embedded Tailscale tsnet is disabled in Kore. Connect via ssh://, https:// (--tls), mosh://, or kore-relay (or expose Kore over your host's existing Tailscale IP)."
        );
    }
    Ok(())
}

pub fn cmd_server_apple(action: AppleAction) -> Result<()> {
    match action {
        AppleAction::PrivacyStatus { json } => {
            #[cfg(target_os = "macos")]
            {
                let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
                let checks = [
                    ("desktop", home.join("Desktop")),
                    ("documents", home.join("Documents")),
                    ("downloads", home.join("Downloads")),
                    ("full_disk_access", home.join("Library/Safari")),
                ];
                let mut rows = Vec::new();
                let mut map = serde_json::Map::new();
                for (name, p) in checks {
                    let status = if !p.exists() {
                        "not_present"
                    } else if std::fs::read_dir(&p).is_ok() {
                        "granted"
                    } else {
                        "denied"
                    };
                    rows.push((name, status, p.display().to_string()));
                    map.insert(
                        name.to_string(),
                        json!({ "status": status, "path": p.display().to_string() }),
                    );
                }
                if json {
                    print_json_pretty(&json!({
                        "platform": "macos",
                        "permissions": map,
                    }))?;
                } else {
                    println!("{:<18} {:<12} PATH", "SCOPE", "STATUS");
                    for (name, status, path) in rows {
                        println!("{name:<18} {status:<12} {path}");
                    }
                }
                Ok(())
            }
            #[cfg(not(target_os = "macos"))]
            {
                if json {
                    print_json_pretty(&json!({
                        "platform": std::env::consts::OS,
                        "supported": false,
                        "note": "Apple privacy checks apply to macOS only.",
                    }))?;
                } else {
                    println!("Apple privacy checks apply to macOS only (current OS: {}).", std::env::consts::OS);
                }
                Ok(())
            }
        }
        AppleAction::GrantFileAccess {
            path,
            no_open,
            json,
        } => {
            #[cfg(target_os = "macos")]
            {
                let probe = path.as_ref().map(|p| {
                    let ok = if p.is_dir() {
                        std::fs::read_dir(p).is_ok()
                    } else {
                        std::fs::metadata(p).is_ok()
                    };
                    (p.display().to_string(), ok)
                });
                let opened = if !no_open {
                    std::process::Command::new("open")
                        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles")
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false)
                } else {
                    false
                };
                if json {
                    print_json_pretty(&json!({
                        "platform": "macos",
                        "opened_settings": opened,
                        "probe": probe.as_ref().map(|(p, ok)| json!({ "path": p, "accessible": ok })),
                    }))?;
                } else {
                    if let Some((p, ok)) = probe {
                        println!("path:     {p} ({})", if ok { "accessible" } else { "denied" });
                    }
                    if opened {
                        println!("Opened macOS Privacy & Security -> Full Disk Access.");
                    } else if no_open {
                        println!("Run without --no-open to open macOS Privacy & Security -> Full Disk Access.");
                    } else {
                        println!("Open System Settings -> Privacy & Security -> Full Disk Access to grant Kore file access.");
                    }
                }
                Ok(())
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (path, no_open);
                if json {
                    print_json_pretty(&json!({
                        "platform": std::env::consts::OS,
                        "supported": false,
                        "note": "Apple file-access grant helper applies to macOS only.",
                    }))?;
                } else {
                    println!("Apple file-access grant helper applies to macOS only.");
                }
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `kore login-server` (SSH bootstrap helper & local/multi-account UDS proxy)
// ---------------------------------------------------------------------------

pub async fn cmd_login_server(args: LoginServerArgs, timeout: Duration) -> Result<()> {
    let rdir = args.runtime_root.clone().unwrap_or_else(default_runtime_dir);
    let sock_path = ensure_local_server_running(&rdir, timeout)?;

    if args.print_socket || args.ensure_running {
        if args.json {
            print_json_pretty(&json!({
                "ok": true,
                "endpoint": format!("unix://{}", sock_path.display()),
                "socket": sock_path.display().to_string(),
                "runtime_dir": rdir.display().to_string(),
            }))?;
        } else {
            println!("{}", sock_path.display());
        }
        return Ok(());
    }

    if args.stdio {
        return bridge_stdio_to_unix(&sock_path).await;
    }

    // Listener proxy mode: listen on the requested Unix socket (default `<runtime-root>/login-server.sock`)
    // and proxy each accepted connection directly to the user's Kore daemon Unix socket.
    let listen_ep = args
        .listen
        .unwrap_or_else(|| format!("unix://{}", rdir.join("login-server.sock").display()));
    let listen_sock_str = listen_ep.strip_prefix("unix://").unwrap_or(&listen_ep);
    let listen_sock = PathBuf::from(listen_sock_str);
    if let Some(parent) = listen_sock.parent() {
        kore_proto::fs_sec::ensure_private_dir(parent)
            .map_err(|e| CliExitError::runtime(format!("prepare {}: {e}", parent.display())))?;
    }
    if listen_sock.exists() {
        let _ = std::fs::remove_file(&listen_sock);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let listener = tokio::net::UnixListener::bind(&listen_sock).map_err(|e| {
            CliExitError::runtime(format!("bind login-server {}: {e}", listen_sock.display()))
        })?;
        let _ = std::fs::set_permissions(&listen_sock, std::fs::Permissions::from_mode(0o600));
        eprintln!(
            "kore login-server listening on unix://{} -> unix://{}",
            listen_sock.display(),
            sock_path.display()
        );
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        loop {
            tokio::select! {
                _ = sigint.recv() => break,
                accepted = listener.accept() => {
                    if let Ok((mut client_stream, _)) = accepted {
                        let target = sock_path.clone();
                        tokio::spawn(async move {
                            if let Ok(mut backend) = tokio::net::UnixStream::connect(&target).await {
                                let _ = tokio::io::copy_bidirectional(&mut client_stream, &mut backend).await;
                            }
                        });
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&listen_sock);
        Ok(())
    }
    #[cfg(not(unix))]
    {
        Err(CliExitError::runtime("login-server requires Unix domain sockets").into())
    }
}

fn ensure_local_server_running(rdir: &Path, timeout: Duration) -> Result<PathBuf> {
    let sock = rdir.join("daemon.sock");
    #[cfg(unix)]
    if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
        return Ok(sock);
    }
    crate::try_autostart_local_daemon(rdir, timeout)
        .map_err(|e| CliExitError::unreachable(format!("start local Kore server: {e}")).into())
}

async fn bridge_stdio_to_unix(sock_path: &Path) -> Result<()> {
    #[cfg(not(unix))]
    {
        let _ = sock_path;
        return Err(CliExitError::runtime("stdio bridge requires Unix domain sockets").into());
    }
    #[cfg(unix)]
    {
        let stream = tokio::net::UnixStream::connect(sock_path).await.map_err(|e| {
            CliExitError::unreachable(format!("connect {}: {e}", sock_path.display()))
        })?;
        let (mut rd, mut wr) = stream.into_split();
        let mut stdin = tokio::io::stdin();
        let mut stdout = tokio::io::stdout();

        let in_to_sock = async {
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                match stdin.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if wr.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = wr.shutdown().await;
        };

        let sock_to_out = async {
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                match rd.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdout.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                        let _ = stdout.flush().await;
                    }
                }
            }
        };

        tokio::select! {
            _ = in_to_sock => {}
            _ = sock_to_out => {}
        }
        Ok(())
    }
}
