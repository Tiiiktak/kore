//! `kore` v2 — Single static Rust binary (Daemon + Relay + Full REX-Parity Multiplexer CLI).

mod client;
mod commands;
mod exit;
mod hooks;
mod hosts;
mod layout_cmds;
mod mosh;
mod net_cmds;
mod skill;
mod ssh_tunnel;
mod tls_client;
mod ws;

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, CommandFactory, Parser, Subcommand, ValueEnum};
use kore_daemon::{serve_with_lock as serve_daemon_with_lock, DaemonConfig};
use kore_proto::auth::generate_token;
use kore_proto::{APP_VERSION, PROTOCOL_VERSION};
use kore_relay::serve as serve_relay;

static STDERR_COLOR: AtomicBool = AtomicBool::new(false);

use crate::client::KoreClient;
use crate::exit::CliExitError;
use crate::hosts::{default_runtime_dir, resolve_target, HostsConfig, ResolvedTarget};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ColorWhen {
    Auto,
    Always,
    Never,
}

#[derive(Parser)]
#[command(
    name = "kore",
    disable_version_flag = true,
    disable_help_subcommand = true,
    about = "Kore v2 — Native Rust multi-host terminal multiplexer"
)]
struct Cli {
    /// Target host alias (from hosts.json), host:port, HTTP(S) URL, or unix:///path/to/daemon.sock
    #[arg(short = 'S', long = "server", global = true)]
    server: Option<String>,

    /// Target client label or ID for client-directed actions
    #[arg(short = 'C', long = "client", env = "KORE_CLIENT", global = true)]
    client: Option<String>,

    /// Bearer authentication token (optional over local 0600 UDS)
    #[arg(short = 'T', long = "token", env = "KORE_TOKEN", global = true)]
    token: Option<String>,

    /// Expected SHA-256 TLS certificate or SPKI fingerprint pin (sha256:... or spki-sha256:...)
    #[arg(long = "fp", alias = "tls-fingerprint", env = "KORE_TLS_FP", global = true)]
    tls_fp: Option<String>,

    /// Start a missing local server automatically when connecting locally
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "true",
        action = ArgAction::Set,
        global = true
    )]
    autostart: bool,

    /// Limit each connection and non-streaming request (e.g. 10s, 500ms, 1m)
    #[arg(long = "timeout", default_value = "10s", global = true)]
    timeout: String,

    /// Control colored CLI output (auto, always, never)
    #[arg(long = "color", value_enum, default_value_t = ColorWhen::Auto, global = true)]
    color: ColorWhen,

    /// Increase diagnostic verbosity (-v info, -vv debug, -vvv trace)
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count, global = true)]
    verbose: u8,

    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum DaemonSubcommand {
    /// Reap foreign PTYs and VT checkpoints homed on a retired daemon
    Reap {
        /// Home daemon `node_id` whose orphaned PTYs and checkpoints should be reaped
        #[arg(long)]
        home: String,
        #[arg(long, env = "KORE_RUNTIME_DIR")]
        runtime_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Run the native Rust kore-daemon (default: local 0600 UDS only; pass --bind for TCP)
    Daemon {
        #[command(subcommand)]
        sub: Option<DaemonSubcommand>,
        /// Optional TCP bind address (omitted = local UDS only; non-loopback requires --tls or --allow-plaintext)
        #[arg(long)]
        bind: Option<SocketAddr>,
        /// Enable HTTPS + WSS on --bind (auto-generates self-signed ECDSA P-256 cert if --tls-cert/--tls-key omitted)
        #[arg(long, env = "KORE_TLS", value_parser = clap::builder::BoolishValueParser::new())]
        tls: bool,
        /// Path to PEM TLS certificate chain (requires --tls-key; implies --tls)
        #[arg(long = "tls-cert", env = "KORE_TLS_CERT")]
        tls_cert: Option<PathBuf>,
        /// Path to PEM TLS private key (requires --tls-cert; implies --tls)
        #[arg(long = "tls-key", env = "KORE_TLS_KEY")]
        tls_key: Option<PathBuf>,
        /// Extra Subject Alternative Name (DNS or IP) for auto-generated TLS cert (repeatable)
        #[arg(long = "tls-san")]
        tls_sans: Vec<String>,
        /// Allow plaintext HTTP/WS on a non-loopback --bind address
        #[arg(long, env = "KORE_ALLOW_PLAINTEXT", value_parser = clap::builder::BoolishValueParser::new())]
        allow_plaintext: bool,
        /// Allow running PTY shells as root (uid 0)
        #[arg(long, env = "KORE_ALLOW_ROOT", value_parser = clap::builder::BoolishValueParser::new())]
        allow_root: bool,
        #[arg(long, env = "KORE_HOST_ID")]
        host_id: Option<String>,
        #[arg(long, env = "KORE_LABEL")]
        label: Option<String>,
        #[arg(long, env = "KORE_RUNTIME_DIR")]
        runtime_dir: Option<PathBuf>,
        #[arg(long, env = "KORE_RELAY_URL")]
        relay: Option<String>,
        #[arg(long, env = "KORE_RELAY_TOKEN")]
        relay_token: Option<String>,
        #[arg(long = "peer")]
        peers: Vec<String>,
        #[arg(long = "join", env = "KORE_JOIN_URL")]
        join: Option<String>,
    },
    /// Run the stateless zero-knowledge kore-relay edge server
    Relay {
        #[arg(long, default_value = "0.0.0.0:8199")]
        bind: SocketAddr,
    },
    /// Create a new persistent terminal block
    New {
        /// Optional label for the new block (max 128 characters)
        #[arg(value_name = "LABEL")]
        label: Option<String>,
        #[arg(short, long)] name: Option<String>,
        #[arg(short = 'd', long)] cwd: Option<String>,
        #[arg(long)] node: Option<String>,
        /// Extra environment variable(s) (`KEY=VAL`, repeatable)
        #[arg(short = 'e', long = "env", value_name = "KEY=VAL")]
        env: Vec<String>,
        #[arg(long)] ephemeral: bool,
        #[arg(long)] json: bool,
        #[arg(last = true)] command: Vec<String>,
    },
    /// List terminal blocks on the target host
    #[command(alias = "list")]
    Ls {
        #[arg(long)] node: Option<String>,
        #[arg(long)] json: bool,
    },
    /// Spawn a block running a command (--wait streams output, auto-removes temp block unless --keep, and returns exit code)
    Run {
        #[arg(short = 'd', long)] cwd: Option<String>,
        #[arg(short, long)] name: Option<String>,
        #[arg(long)] node: Option<String>,
        /// Extra environment variable(s) (`KEY=VAL`, repeatable)
        #[arg(short = 'e', long = "env", value_name = "KEY=VAL")]
        env: Vec<String>,
        #[arg(short, long)] wait: bool,
        /// Keep the terminal block after `run --wait` finishes instead of auto-removing it
        #[arg(long)] keep: bool,
        #[arg(long)] ephemeral: bool,
        #[arg(long)] json: bool,
        #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Attach interactively to a terminal block over unified WS v2 or mosh (Ctrl-] to detach)
    Attach {
        target: String,
        #[arg(long)] relay_host: Option<String>,
        #[arg(long)] node: Option<String>,
        /// Transport override (auto, https, http, ssh, mosh, unix)
        #[arg(long)] transport: Option<String>,
    },
    /// Send text input to a terminal block (reads stdin if text is omitted)
    Send {
        target: String,
        text: Option<String>,
        #[arg(long, alias = "submit")] enter: bool,
        #[arg(long)] raw: bool,
        #[arg(long)] node: Option<String>,
    },
    /// Send named keys (Enter, Tab, Esc, BSpace, Up/Down/Left/Right, Home/End, PgUp/PgDn, C-a..C-z, Space)
    #[command(name = "send-key")]
    SendKey {
        target: String,
        #[arg(required = true)] keys: Vec<String>,
        #[arg(long)] node: Option<String>,
    },
    /// Capture screen and/or scrollback text from a terminal block
    Capture {
        target: String,
        #[arg(short = 'n', long, default_value_t = 200)] lines: usize,
        #[arg(long)] ansi: bool,
        #[arg(long)] screen: bool,
        #[arg(long)] node: Option<String>,
    },
    /// Wake a dormant block restored from VtStore checkpoint
    Wake { target: String, #[arg(long)] node: Option<String> },
    /// Kill a terminal block and its PTY shim
    Kill { target: String, #[arg(long)] node: Option<String> },
    /// Split a layout pane (spawns a new block unless --new-block is passed)
    Split(layout_cmds::SplitArgs),
    /// Focus a block by ID or direction (left|right|up|down|next|prev)
    Focus(layout_cmds::FocusArgs),
    /// Toggle zoom on a block (defaults to focused block)
    Zoom(layout_cmds::ZoomArgs),
    /// Move a block next to another block in the split tree
    Move(layout_cmds::MoveArgs),
    /// Swap two blocks in-place inside the split tree
    Swap(layout_cmds::SwapArgs),
    /// Resize a split border by relative delta or explicit ratio
    Resize(layout_cmds::ResizeArgs),
    /// Print the authoritative split layout tree (--json for raw JSON)
    Layout {
        #[arg(long)] json: bool,
    },
    /// Copy files to/from a remote host (:remote/path local/path or local/path :remote/path)
    Cp { src: String, dst: String, #[arg(long)] node: Option<String> },
    /// Manage real TCP port forwards on the target host
    #[command(alias = "fwd")]
    Forward { #[command(subcommand)] action: Option<ForwardAction> },
    /// Broadcast an open-url event to connected browser/workbench clients
    Open { url: String },
    /// Stream live WS v2 `events_sub` JSON lines until Ctrl-C
    Events {
        #[arg(long)] json: bool,
    },
    /// Wait for a terminal block to exit and exit with its child exit code
    Wait {
        target: String,
        /// Maximum duration to wait (e.g. 30s, 5m)
        #[arg(long = "for", alias = "wait-timeout")]
        wait_for: Option<String>,
        #[arg(long)]
        node: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Inspect and call the Kore server API (`api call`, `api list`, `api describe`, or `api raw`)
    Api {
        #[command(subcommand)]
        action: ApiAction,
    },
    /// Generate a short-lived single-use kore://pair pairing code, URI, and terminal QR code
    Pair {
        /// Display name embedded in the pairing URI (defaults to daemon label)
        #[arg(long)]
        name: Option<String>,
        /// Pairing session lifetime (e.g. 5m, 300s; clamped 60s..30m)
        #[arg(long)]
        ttl: Option<String>,
        /// Override advertised endpoint address(es) (repeatable)
        #[arg(long = "addr")]
        addrs: Vec<String>,
        /// Preferred transport hint (https, http, ssh, mosh)
        #[arg(long)]
        transport: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Manage ~/.config/kore/hosts.json and query cluster/relay hosts
    Hosts { #[command(subcommand)] action: Option<HostsAction> },
    /// Show resolved server, Kore environment variables, and target host info
    Whoami {
        #[arg(long)] json: bool,
    },
    /// Show, inspect, setup, or remove agent skill stubs and SessionStart hooks
    Skill { #[command(subcommand)] action: Option<SkillAction> },
    /// Print version information
    Version {
        #[arg(long)] json: bool,
    },
    /// Help about any command
    Help {
        /// Optional command path (unknown topics print root help and exit 0)
        topic: Vec<String>,
    },
    /// Internal entrypoints invoked by skill stubs and SessionStart hooks
    #[command(name = "__internal", hide = true)]
    Internal { #[command(subcommand)] action: InternalAction },
}

#[derive(Subcommand)]
enum ApiAction {
    /// Call a server API method with optional JSON arguments
    Call {
        method: String,
        args: Option<String>,
    },
    /// List available server API methods
    List {
        #[arg(long)] json: bool,
    },
    /// Describe a server API method
    Describe {
        method: String,
        #[arg(long)] json: bool,
    },
    /// Send a raw REST HTTP request (`kore api raw GET /api/v2/roster`)
    Raw {
        method: String,
        path: String,
        #[arg(short = 'd', long)]
        data: Option<String>,
    },
}

#[derive(Subcommand)]
enum ForwardAction {
    /// List active TCP tunnels
    List {
        #[arg(long)]
        node: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Create a TCP tunnel (`127.0.0.1:<listen_port>` -> `<target_host:port>`)
    Add {
        listen_port: u16,
        target: String,
        #[arg(long)]
        node: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Remove an active TCP tunnel by ID
    Rm {
        id: String,
        #[arg(long)]
        node: Option<String>,
    },
}

#[derive(Subcommand)]
enum HostsAction {
    /// List configured hosts and query connected cluster/relay hosts
    List {
        #[arg(long)] json: bool,
    },
    /// Add a host via `kore://pair?...` or `<ALIAS> <https://|http://|ssh://|mosh://|unix://>`
    Add {
        /// Either a `kore://pair?...` URI, a host alias (when ENDPOINT is given), or an endpoint URL
        target: String,
        /// Endpoint URL when TARGET is a host alias
        endpoint: Option<String>,
        /// Override saved host alias
        #[arg(long)]
        alias: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        node_ip: Option<String>,
        #[arg(long)]
        default: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove a host alias from ~/.config/kore/hosts.json
    Rm { alias: String },
    /// Mark a configured host alias as the default
    Default { alias: String },
}

#[derive(Subcommand)]
enum SkillAction {
    /// Print the complete Kore v2 CLI skill guide
    Show,
    /// Check SKILL.md stubs and SessionStart hooks across supported agents
    Status {
        #[arg(long)] json: bool,
    },
    /// Atomically install v2 SKILL.md stubs and merge SessionStart hooks without clobbering user hooks
    #[command(alias = "install")]
    Setup {
        /// Overwrite foreign SKILL.md files not installed by Kore
        #[arg(long)]
        force: bool,
    },
    /// Remove Kore-owned SKILL.md stubs and SessionStart hooks (preserves user hooks)
    Remove {
        /// Also remove foreign SKILL.md files
        #[arg(long)]
        force: bool,
    },
    /// Legacy alias for `kore __internal session-start`
    #[command(name = "hook-env", hide = true)]
    HookEnv,
}

#[derive(Subcommand)]
enum InternalAction {
    /// Emit the live Kore CLI guide for the installed binary version
    Skill,
    /// Emit concise SessionStart context when inside a Kore terminal (silent otherwise)
    #[command(name = "session-start")]
    SessionStart {
        #[arg(long)]
        agent: Option<String>,
    },
}

fn default_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

fn read_nonempty_token_with_retry(tok_path: &std::path::Path) -> Result<String> {
    for attempt in 0..25 {
        kore_proto::fs_sec::verify_private_file(tok_path)?;
        let existing = std::fs::read_to_string(tok_path)?;
        let t = existing.trim();
        if !t.is_empty() {
            return Ok(t.to_string());
        }
        if attempt < 24 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    anyhow::bail!("token file {} is empty", tok_path.display());
}

fn load_or_create_token(explicit: Option<&str>, runtime_dir: &std::path::Path) -> Result<String> {
    // Always verify/create private 0700 runtime directory before touching secrets.
    kore_proto::fs_sec::ensure_private_dir(runtime_dir)?;
    if let Some(t) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(t.to_string());
    }
    let tok_path = runtime_dir.join("token");
    if tok_path.exists() {
        return read_nonempty_token_with_retry(&tok_path);
    }
    let tok = generate_token();
    match kore_proto::fs_sec::write_private_file_new(&tok_path, format!("{tok}\n").as_bytes()) {
        Ok(()) => Ok(tok),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            read_nonempty_token_with_retry(&tok_path)
        }
        Err(e) => Err(e.into()),
    }
}

fn color_enabled_for_stream(color: ColorWhen, is_tty: bool) -> bool {
    match color {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => is_tty && std::env::var_os("NO_COLOR").is_none(),
    }
}

fn init_tracing(is_server: bool, verbose: u8, color: ColorWhen) {
    let default_level = match (is_server, verbose) {
        (true, 0) => "info",
        (true, 1) => "debug",
        (true, _) => "trace",
        (false, 0) => "warn",
        (false, 1) => "info",
        (false, 2) => "debug",
        (false, _) => "trace",
    };
    let stderr_ansi = color_enabled_for_stream(color, std::io::stderr().is_terminal());
    STDERR_COLOR.store(stderr_ansi, Ordering::Relaxed);
    let log_ansi = if is_server {
        color_enabled_for_stream(color, std::io::stdout().is_terminal())
    } else {
        stderr_ansi
    };
    let builder = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_level)),
        )
        .with_ansi(log_ansi)
        .with_target(false);
    if is_server {
        builder.init();
    } else {
        builder.with_writer(std::io::stderr).init();
    }
}

fn try_autostart_local_daemon(
    runtime_dir: &std::path::Path,
    timeout: Duration,
) -> std::result::Result<PathBuf, String> {
    let sock_path = runtime_dir.join("daemon.sock");
    kore_proto::fs_sec::ensure_private_dir(runtime_dir)
        .map_err(|e| format!("verify runtime dir {}: {e}", runtime_dir.display()))?;
    let exe = std::env::current_exe().map_err(|e| format!("resolve current executable: {e}"))?;

    let err_log_path = runtime_dir.join(format!("autostart.{}.stderr.log", std::process::id()));
    let err_file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&err_log_path)
        .map_err(|e| format!("open autostart stderr log: {e}"))?;

    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .arg("--runtime-dir")
        .arg(runtime_dir)
        // Autostarted local daemon is UDS-only; strip cluster/TCP env vars so a
        // caller shell with KORE_JOIN_URL/KORE_BIND/KORE_RELAY_URL does not cause
        // `kore daemon` to reject `--join` without `--bind`.
        .env_remove("KORE_JOIN_URL")
        .env_remove("KORE_BIND")
        .env_remove("KORE_RELAY_URL")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(err_file));
    #[cfg(unix)]
    {
        // Honour explicit root opt-in via KORE_ALLOW_ROOT only (matching BoolishValueParser);
        // never bypass `kore daemon`'s root guard silently when euid == 0 without opt-in.
        let env_allow_root = std::env::var("KORE_ALLOW_ROOT")
            .ok()
            .is_some_and(|v| {
                matches!(
                    v.trim().to_ascii_lowercase().as_str(),
                    "1" | "y" | "yes" | "t" | "true" | "on"
                )
            });
        if env_allow_root {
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
        .map_err(|e| format!("spawn local kore daemon: {e}"))?;

    // Poll for the full `--timeout` budget (a cold start may compile kore-pty-shim).
    let poll_budget = timeout;
    let deadline = std::time::Instant::now() + poll_budget;
    let mut child_waited = false;
    let mut early_exit: Option<(std::process::ExitStatus, String)> = None;
    loop {
        #[cfg(unix)]
        if std::os::unix::net::UnixStream::connect(&sock_path).is_ok() {
            let _ = std::fs::remove_file(&err_log_path);
            return Ok(sock_path);
        }
        if !child_waited {
            if let Ok(Some(status)) = child.try_wait() {
                child_waited = true;
                let detail = std::fs::read_to_string(&err_log_path)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let _ = std::fs::remove_file(&err_log_path);
                // Hard local config refusal (e.g. root without --allow-root) cannot be
                // won by a sibling autostart; fail fast. Any other early exit may be a
                // lost concurrent startup race, so keep polling the socket until deadline.
                let hard_refusal = detail.contains("refusing to run kore-daemon")
                    || detail.contains("refusing plaintext");
                if hard_refusal {
                    return Err(format!("daemon exited early ({status}): {detail}"));
                }
                early_exit = Some((status, detail));
            }
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let detail = if let Some((status, detail)) = early_exit {
        if detail.is_empty() {
            return Err(format!("daemon exited early with {status}"));
        }
        return Err(format!("daemon exited early ({status}): {detail}"));
    } else {
        let d = std::fs::read_to_string(&err_log_path)
            .unwrap_or_default()
            .trim()
            .to_string();
        let _ = std::fs::remove_file(&err_log_path);
        d
    };
    if detail.is_empty() {
        Err(format!("timed out after {poll_budget:?} waiting for daemon socket"))
    } else {
        Err(format!("timed out after {poll_budget:?}: {detail}"))
    }
}

fn make_client(
    server: Option<&str>,
    client_target: Option<&str>,
    token: Option<&str>,
    tls_fp: Option<&str>,
    node_override: Option<&str>,
    timeout: Duration,
    autostart: bool,
) -> Result<(KoreClient, ResolvedTarget)> {
    let cfg = HostsConfig::load_default();
    let mut resolved = resolve_target(server, token, node_override, &cfg)?;
    if let Some(fp) = tls_fp.map(str::trim).filter(|s| !s.is_empty()) {
        resolved.tls_fingerprint = Some(fp.to_string());
    }
    if resolved.source == "fallback" {
        let rdir = default_runtime_dir();
        let sock = rdir.join("daemon.sock");
        resolved.server = format!("unix://{}", sock.display());
        if autostart {
            match try_autostart_local_daemon(&rdir, timeout) {
                Ok(started) => {
                    resolved.server = format!("unix://{}", started.display());
                    resolved.source = "uds:autostart".into();
                }
                Err(detail) => {
                    return Err(CliExitError::unreachable(format!(
                        "could not start a local Kore server at {}: {detail}",
                        sock.display()
                    ))
                    .into());
                }
            }
        } else {
            resolved.source = "uds:default".into();
        }
    }
    let client = KoreClient::with_transport(
        resolved.server.clone(),
        resolved.token.clone(),
        resolved.node_ip.clone(),
        client_target.map(String::from),
        resolved.tls_fingerprint.as_deref(),
        timeout,
        autostart,
    )?;
    Ok((client, resolved))
}

fn format_error_prefix() -> &'static str {
    if STDERR_COLOR.load(Ordering::Relaxed) {
        "\x1b[1;31mError:\x1b[0m"
    } else {
        "Error:"
    }
}

fn pre_init_stderr_color_from_args() {
    use std::io::IsTerminal;
    let args: Vec<String> = std::env::args().collect();
    let mut color = ColorWhen::Auto;
    let mut i = 1;
    while i < args.len() {
        if let Some(v) = args[i].strip_prefix("--color=") {
            match v {
                "always" => color = ColorWhen::Always,
                "never" => color = ColorWhen::Never,
                "auto" => color = ColorWhen::Auto,
                _ => {}
            }
        } else if args[i] == "--color" {
            if let Some(v) = args.get(i + 1) {
                match v.as_str() {
                    "always" => color = ColorWhen::Always,
                    "never" => color = ColorWhen::Never,
                    "auto" => color = ColorWhen::Auto,
                    _ => {}
                }
                i += 1;
            }
        }
        i += 1;
    }
    let use_color = match color {
        ColorWhen::Always => true,
        ColorWhen::Never => false,
        ColorWhen::Auto => std::env::var_os("NO_COLOR").is_none() && std::io::stderr().is_terminal(),
    };
    STDERR_COLOR.store(use_color, Ordering::Relaxed);
}

fn invoked_command_usage(args: &[String]) -> (String, String) {
    let mut root = Cli::command();
    root.build();
    let mut sub_path: Vec<String> = Vec::new();
    {
        let mut cur: &clap::Command = &root;
        let mut i = 1usize;
        while i < args.len() {
            let a = &args[i];
            if a == "--" {
                break;
            }
            if a.starts_with('-') {
                if matches!(
                    a.as_str(),
                    "-S" | "--server"
                        | "-C"
                        | "--client"
                        | "-T"
                        | "--token"
                        | "--fp"
                        | "--tls-fingerprint"
                        | "--timeout"
                        | "--color"
                ) {
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if let Some(next) = cur.find_subcommand(a) {
                sub_path.push(next.get_name().to_string());
                cur = next;
                i += 1;
                continue;
            }
            break;
        }
    }
    let mut cur: &mut clap::Command = &mut root;
    for name in &sub_path {
        cur = cur
            .find_subcommand_mut(name)
            .expect("validated subcommand exists");
    }
    let usage = cur.render_usage().to_string();
    let usage_line = usage
        .strip_prefix("Usage: ")
        .unwrap_or(&usage)
        .trim()
        .to_string();
    let mut path = Vec::with_capacity(1 + sub_path.len());
    path.push("kore".to_string());
    path.extend(sub_path);
    (path.join(" "), usage_line)
}

fn format_clap_error_body(e: &clap::Error) -> String {
    let raw = e.to_string();
    let body = raw
        .split("\n\nUsage:")
        .next()
        .unwrap_or(&raw)
        .trim();
    body.strip_prefix("error: ").unwrap_or(body).to_string()
}

#[tokio::main]
async fn main() {
    pre_init_stderr_color_from_args();
    let raw_args: Vec<String> = std::env::args().collect();
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            match e.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = e.print();
                    std::process::exit(0);
                }
                _ => {
                    let (cmd_path, usage_line) = invoked_command_usage(&raw_args);
                    let err_body = format_clap_error_body(&e);
                    eprintln!(
                        "{} {err_body}\n\nUsage:\n  {usage_line}\n\nRun \"{cmd_path} --help\" for more information.",
                        format_error_prefix()
                    );
                    std::process::exit(exit::EXIT_USAGE);
                }
            }
        }
    };
    if let Err(err) = run_main(cli).await {
        let code = exit::classify_error(&err);
        if code == exit::EXIT_USAGE {
            let (cmd_path, usage_line) = invoked_command_usage(&raw_args);
            eprintln!(
                "{} {err:#}\n\nUsage:\n  {usage_line}\n\nRun \"{cmd_path} --help\" for more information.",
                format_error_prefix()
            );
        } else {
            eprintln!("{} {err:#}", format_error_prefix());
        }
        std::process::exit(code);
    }
}

async fn run_main(cli: Cli) -> Result<()> {
    let Cli {
        server,
        client: client_target,
        token,
        tls_fp,
        autostart,
        timeout,
        color,
        verbose,
        cmd,
    } = cli;
    let is_server = matches!(cmd, Command::Daemon { sub: None, .. } | Command::Relay { .. });
    init_tracing(is_server, verbose, color);
    let req_timeout = exit::parse_duration(&timeout)?;

    let srv = server.as_deref();
    let cli_tgt = client_target.as_deref();
    let tok = token.as_deref();
    let fp = tls_fp.as_deref();

    match cmd {
        Command::Daemon {
            sub: Some(DaemonSubcommand::Reap {
                home,
                runtime_dir,
                json,
            }),
            ..
        } => {
            let home_trimmed = home.trim();
            let home_canonical = match uuid::Uuid::parse_str(home_trimmed) {
                Ok(u) => u.hyphenated().to_string(),
                Err(_) => {
                    return Err(CliExitError::usage(format!(
                        "--home must be a valid node UUID (got {home_trimmed:?})"
                    ))
                    .into());
                }
            };
            let home_trimmed = home_canonical.as_str();
            let rdir = runtime_dir.unwrap_or_else(default_runtime_dir);
            let sock_path = rdir.join("daemon.sock");
            let (reaped_ptys, deleted_checkpoints, via_daemon) = if sock_path.exists() {
                let c = KoreClient::with_options(
                    format!("unix://{}", sock_path.display()),
                    String::new(),
                    None,
                    None,
                    req_timeout,
                    false,
                )?;
                match c
                    .api(
                        "POST",
                        "/api/v2/daemon/reap-foreign",
                        Some(&serde_json::json!({ "home_node_id": home_trimmed })),
                    )
                    .await
                {
                    Ok(v) => (
                        v["reaped_ptys"].as_u64().unwrap_or(0) as usize,
                        v["deleted_checkpoints"].as_u64().unwrap_or(0) as usize,
                        true,
                    ),
                    Err(e) if crate::exit::classify_error(&e) == crate::exit::EXIT_UNREACHABLE => {
                        let home_id = kore_proto::object_model::NodeId::from(home_trimmed);
                        let (p, cp) = kore_daemon::boot::reap_foreign_home_offline(&rdir, &home_id).await?;
                        (p, cp, false)
                    }
                    Err(e) => return Err(e),
                }
            } else {
                let home_id = kore_proto::object_model::NodeId::from(home_trimmed);
                let (p, cp) = kore_daemon::boot::reap_foreign_home_offline(&rdir, &home_id).await?;
                (p, cp, false)
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "home_node_id": home_trimmed,
                        "reaped_ptys": reaped_ptys,
                        "deleted_checkpoints": deleted_checkpoints,
                        "via_daemon": via_daemon,
                    }))?
                );
            } else {
                println!(
                    "reaped {reaped_ptys} PTY(s) and {deleted_checkpoints} checkpoint(s) for home {home_trimmed}"
                );
            }
            return Ok(());
        }
        Command::Daemon {
            sub: None,
            bind,
            tls,
            tls_cert,
            tls_key,
            tls_sans,
            allow_plaintext,
            allow_root,
            host_id,
            label,
            runtime_dir,
            relay,
            relay_token,
            peers,
            join,
        } => {
            #[cfg(unix)]
            if unsafe { libc::geteuid() } == 0 && !allow_root {
                return Err(CliExitError::usage(
                    "refusing to run kore-daemon shells as root (uid 0); pass --allow-root or set KORE_ALLOW_ROOT=1 to opt in",
                )
                .into());
            }
            let effective_tls = tls || tls_cert.is_some() || tls_key.is_some();
            if tls_cert.is_some() != tls_key.is_some() {
                return Err(CliExitError::usage(
                    "both --tls-cert and --tls-key must be provided together",
                )
                .into());
            }
            if let Some(addr) = bind {
                if !addr.ip().is_loopback() && !effective_tls && !allow_plaintext {
                    return Err(CliExitError::usage(format!(
                        "refusing plaintext non-loopback listener {addr} without TLS; pass --tls, bind loopback, omit --bind for local UDS only, or pass --allow-plaintext (KORE_ALLOW_PLAINTEXT=1)"
                    ))
                    .into());
                }
            }
            let rdir = runtime_dir.unwrap_or_else(default_runtime_dir);
            // Acquire the exclusive daemon lock BEFORE reading or creating `token`
            // so concurrent first-run autostarts never race on O_EXCL token creation.
            kore_proto::fs_sec::ensure_private_dir(&rdir)?;
            let lock_path = rdir.join("daemon.lock");
            let daemon_lock = kore_proto::fs_sec::acquire_exclusive_lock(&lock_path)
                .map_err(|e| anyhow::anyhow!("acquire daemon lock {}: {e}", lock_path.display()))?;
            let daemon_token = load_or_create_token(tok, &rdir)?;
            let tok_path = rdir.join("token");
            let hn = default_hostname();
            let hid = host_id.unwrap_or(hn);
            let lbl = label.unwrap_or_else(|| hid.clone());
            if let Some(addr) = bind {
                let scheme = if effective_tls { "https" } else { "http" };
                eprintln!(
                    "kore-daemon v{APP_VERSION} starting on {scheme}://{addr} + unix://{}/daemon.sock (host={hid}, token_file={})",
                    rdir.display(),
                    tok_path.display()
                );
            } else {
                eprintln!(
                    "kore-daemon v{APP_VERSION} starting local-only on unix://{}/daemon.sock (host={hid})",
                    rdir.display()
                );
            }
            serve_daemon_with_lock(
                DaemonConfig {
                    bind,
                    host_id: hid,
                    label: lbl,
                    token: daemon_token,
                    runtime_dir: rdir,
                    relay_url: relay,
                    relay_token,
                    peers,
                    join_url: join,
                    tls_enabled: effective_tls,
                    tls_cert,
                    tls_key,
                    tls_sans,
                },
                daemon_lock,
            )
            .await
        }
        Command::Relay { bind } => {
            let relay_tok = match tok.map(str::trim).filter(|s| !s.is_empty()) {
                Some(t) => t.to_string(),
                None => {
                    let rdir = default_runtime_dir();
                    let t = load_or_create_token(None, &rdir)?;
                    eprintln!("relay token saved at {}/token", rdir.display());
                    t
                }
            };
            eprintln!("kore-relay v{APP_VERSION} listening on http://{bind}");
            serve_relay(bind, relay_tok).await
        }
        Command::New { label, name, cwd, node, env, ephemeral, json, command } => {
            let effective_name = name.or(label);
            if let Some(ref lbl) = effective_name {
                if lbl.trim().chars().count() > 128 {
                    return Err(CliExitError::usage("label must be at most 128 characters").into());
                }
                if lbl.chars().any(char::is_control) {
                    return Err(CliExitError::usage("label must not contain control characters").into());
                }
            }
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_new(&c, effective_name, cwd, node.as_deref(), &env, ephemeral, command, json).await
        }
        Command::Ls { node, json } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_ls(&c, node.as_deref(), json).await
        }
        Command::Run { cwd, name, node, env, wait, keep, ephemeral, json, command } => {
            if let Some(ref lbl) = name {
                if lbl.trim().chars().count() > 128 {
                    return Err(CliExitError::usage("label must be at most 128 characters").into());
                }
            }
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            let outcome = commands::cmd_run(&c, name, cwd, node.as_deref(), &env, wait, keep, ephemeral, command, json).await?;
            if outcome.exit_code != 0 {
                eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                std::process::exit(outcome.exit_code);
            }
            Ok(())
        }
        Command::Attach { target, relay_host, node, transport } => {
            let want_mosh = transport
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("mosh"));
            let cfg = HostsConfig::load_default();
            let resolved = resolve_target(srv, tok, node.as_deref(), &cfg)?;
            if let Ok(spec) = kore_proto::endpoint::KoreEndpointSpec::parse_or_host_port(&resolved.server) {
                if let kore_proto::endpoint::KoreEndpointSpec::Mosh(mosh_spec) = spec {
                    return mosh::run_mosh_attach(&mosh_spec, Some(&target));
                }
                if want_mosh {
                    let mosh_spec = match spec {
                        kore_proto::endpoint::KoreEndpointSpec::Ssh(s) => kore_proto::endpoint::MoshEndpoint {
                            user: s.user,
                            host: s.host,
                            ssh_port: s.ssh_port,
                            udp_port: None,
                            identity: s.identity,
                            block: Some(target.clone()),
                        },
                        kore_proto::endpoint::KoreEndpointSpec::Http(h) => kore_proto::endpoint::MoshEndpoint {
                            user: None,
                            host: h.host,
                            ssh_port: None,
                            udp_port: None,
                            identity: None,
                            block: Some(target.clone()),
                        },
                        kore_proto::endpoint::KoreEndpointSpec::Unix { .. } => {
                            return Err(CliExitError::usage(
                                "--transport mosh requires a remote host endpoint (mosh://, ssh://, or https://), not unix://",
                            )
                            .into());
                        }
                        kore_proto::endpoint::KoreEndpointSpec::Mosh(m) => m,
                    };
                    return mosh::run_mosh_attach(&mosh_spec, Some(&target));
                }
            } else if want_mosh {
                return Err(CliExitError::usage(
                    "--transport mosh requires a remote host endpoint",
                )
                .into());
            }
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            ws::attach(&c, &target, node.as_deref(), relay_host.as_deref()).await
        }
        Command::Send { target, text, enter, raw, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_send(&c, &target, text, enter, raw, node.as_deref(), false).await
        }
        Command::SendKey { target, keys, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_send_key(&c, &target, &keys, node.as_deref(), false).await
        }
        Command::Capture { target, lines, ansi, screen, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_capture(&c, &target, lines, ansi, screen, node.as_deref(), false).await
        }
        Command::Wake { target, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_wake(&c, &target, node.as_deref(), false).await
        }
        Command::Kill { target, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_kill(&c, &target, node.as_deref(), false).await
        }
        Command::Split(args) => {
            let json_out = args.json;
            let (c, _) = make_client(srv, cli_tgt, tok, fp, args.node.as_deref(), req_timeout, autostart)?;
            layout_cmds::cmd_split(&c, args, json_out).await
        }
        Command::Focus(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_focus(&c, args, false).await
        }
        Command::Zoom(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_zoom(&c, args, false).await
        }
        Command::Move(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_move(&c, args, false).await
        }
        Command::Swap(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_swap(&c, args, false).await
        }
        Command::Resize(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_resize(&c, args, false).await
        }
        Command::Layout { json } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            layout_cmds::cmd_layout(&c, json).await
        }
        Command::Cp { src, dst, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            net_cmds::cmd_cp(&c, &src, &dst, node.as_deref(), false).await
        }
        Command::Forward { action } => match action.unwrap_or(ForwardAction::List { node: None, json: false }) {
            ForwardAction::List { node, json } => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                net_cmds::cmd_forward_list(&c, node.as_deref(), json).await
            }
            ForwardAction::Add { listen_port, target, node, json } => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                net_cmds::cmd_forward_add(&c, listen_port, &target, node.as_deref(), json).await
            }
            ForwardAction::Rm { id, node } => {
                let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
                net_cmds::cmd_forward_rm(&c, &id, node.as_deref(), false).await
            }
        },
        Command::Open { url } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            net_cmds::cmd_open(&c, &url, false).await
        }
        Command::Events { json } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            ws::stream_events(&c, json).await
        }
        Command::Wait { target, wait_for, node, json } => {
            let wait_dur = match wait_for {
                Some(raw) => Some(exit::parse_duration(&raw)?),
                None => None,
            };
            let (c, _) = make_client(srv, cli_tgt, tok, fp, node.as_deref(), req_timeout, autostart)?;
            let outcome = ws::wait_block(&c, &target, node.as_deref(), wait_dur, false).await?;
            if json {
                if outcome.exit_code == 0 {
                    println!(
                        "{}",
                        serde_json::to_string(&serde_json::json!({
                            "exit_code": 0,
                        }))?
                    );
                } else {
                    println!(
                        "{}",
                        serde_json::to_string(&serde_json::json!({
                            "exit_code": outcome.json_exit_code(),
                            "error": outcome.error_message(),
                        }))?
                    );
                }
            }
            if outcome.exit_code != 0 {
                eprintln!("{} {}", format_error_prefix(), outcome.error_message());
                std::process::exit(outcome.exit_code);
            }
            Ok(())
        }
        Command::Api { action } => {
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            match action {
                ApiAction::Call { method, args } => {
                    net_cmds::cmd_api_call(&c, &method, args.as_deref()).await
                }
                ApiAction::List { json } => net_cmds::cmd_api_list(&c, json).await,
                ApiAction::Describe { method, json } => {
                    net_cmds::cmd_api_describe(&c, &method, json).await
                }
                ApiAction::Raw { method, path, data } => {
                    net_cmds::cmd_api(&c, &method, &path, data.as_deref()).await
                }
            }
        }
        Command::Pair { name, ttl, addrs, transport, json } => {
            let ttl_s = match ttl {
                Some(raw) => Some(exit::parse_duration(&raw)?.as_secs()),
                None => None,
            };
            let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            net_cmds::cmd_pair(&c, name, ttl_s, addrs, transport, json).await
        }
        Command::Hosts { action } => match action.unwrap_or(HostsAction::List { json: false }) {
            HostsAction::List { json } => {
                let cfg = HostsConfig::load_default();
                let (c, _) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
                net_cmds::cmd_hosts_list(&c, &cfg, json).await
            }
            HostsAction::Add { target, endpoint, alias, token: host_tok, node_ip, default, json } => {
                let mut cfg = HostsConfig::load_default();
                net_cmds::cmd_hosts_add(
                    &mut cfg,
                    target,
                    endpoint,
                    alias,
                    host_tok,
                    tls_fp,
                    node_ip,
                    default,
                    req_timeout,
                    json,
                )
                .await
            }
            HostsAction::Rm { alias } => {
                let mut cfg = HostsConfig::load_default();
                net_cmds::cmd_hosts_rm(&mut cfg, &alias, false)
            }
            HostsAction::Default { alias } => {
                let mut cfg = HostsConfig::load_default();
                net_cmds::cmd_hosts_default(&mut cfg, &alias, false)
            }
        },
        Command::Whoami { json } => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, fp, None, req_timeout, autostart)?;
            net_cmds::cmd_whoami(&c, &resolved, json).await
        }
        Command::Skill { action } => match action.unwrap_or(SkillAction::Show) {
            SkillAction::Show => {
                skill::show();
                Ok(())
            }
            SkillAction::Status { json } => {
                skill::status(json);
                Ok(())
            }
            SkillAction::Setup { force } => skill::setup(force),
            SkillAction::Remove { force } => skill::remove(force),
            SkillAction::HookEnv => {
                hooks::session_start(None);
                Ok(())
            }
        },
        Command::Version { json } => {
            let vt_ver = kore_daemon::vt_engine_version();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "version": APP_VERSION,
                        "protocol": PROTOCOL_VERSION,
                        "vt_engine": vt_ver,
                    }))?
                );
            } else {
                println!("kore {APP_VERSION} (protocol v{PROTOCOL_VERSION}, vt {vt_ver})");
            }
            Ok(())
        }
        Command::Help { topic } => {
            let mut root = Cli::command();
            root.build();
            let mut resolved: Vec<String> = Vec::new();
            let mut matched = true;
            {
                let mut cur: &clap::Command = &root;
                for seg in &topic {
                    if let Some(sub) = cur.find_subcommand(seg) {
                        resolved.push(sub.get_name().to_string());
                        cur = sub;
                    } else {
                        matched = false;
                        break;
                    }
                }
            }
            if matched && !resolved.is_empty() {
                let mut cur: &mut clap::Command = &mut root;
                for name in &resolved {
                    cur = cur
                        .find_subcommand_mut(name)
                        .expect("validated subcommand exists");
                }
                cur.print_long_help()?;
            } else {
                Cli::command().print_long_help()?;
            }
            println!();
            Ok(())
        }
        Command::Internal { action } => match action {
            InternalAction::Skill => {
                skill::show();
                Ok(())
            }
            InternalAction::SessionStart { agent } => {
                hooks::session_start(agent.as_deref());
                Ok(())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_flag_matches_cobra_bool_semantics() {
        // Bare `--autostart` is true and does not swallow the subcommand.
        let c1 = Cli::try_parse_from(["kore", "--autostart", "ls"]).expect("bare --autostart");
        assert!(c1.autostart);
        assert!(matches!(c1.cmd, Command::Ls { .. }));

        // `--autostart=false` sets false.
        let c2 = Cli::try_parse_from(["kore", "--autostart=false", "ls"]).expect("--autostart=false");
        assert!(!c2.autostart);
        assert!(matches!(c2.cmd, Command::Ls { .. }));

        // Space-separated `--autostart false ls` must be rejected (`false` is treated as subcommand).
        assert!(Cli::try_parse_from(["kore", "--autostart", "false", "ls"]).is_err());
    }

    #[test]
    fn api_call_and_new_positional_label_parse_cleanly() {
        let c1 = Cli::try_parse_from(["kore", "api", "call", "does.not.exist", "{}"])
            .expect("api call");
        assert!(matches!(
            c1.cmd,
            Command::Api {
                action: ApiAction::Call { .. }
            }
        ));

        let c2 = Cli::try_parse_from(["kore", "new", "my-session"]).expect("new positional label");
        match c2.cmd {
            Command::New { label, .. } => assert_eq!(label.as_deref(), Some("my-session")),
            _ => panic!("expected Command::New"),
        }
    }

    #[test]
    fn no_global_json_flag_and_subcommand_usage_includes_kore() {
        // Root must NOT accept global `--json` (matching Rex).
        assert!(Cli::try_parse_from(["kore", "--json", "ls"]).is_err());
        assert!(Cli::try_parse_from(["kore", "send", "blk", "hi", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "kill", "blk", "--json"]).is_err());
        assert!(Cli::try_parse_from(["kore", "capture", "blk", "--json"]).is_err());

        // Subcommands that Rex gives `--json` still accept it.
        assert!(Cli::try_parse_from(["kore", "ls", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "whoami", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "version", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "wait", "blk", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "split", "--json"]).is_ok());

        // Usage helper preserves full binary + subcommand name (`kore ls`).
        let (path, usage) = invoked_command_usage(&["kore".into(), "ls".into()]);
        assert_eq!(path, "kore ls");
        assert!(usage.starts_with("kore ls"), "unexpected usage: {usage}");

        // L5(b): Missing-arg clap errors preserve detail lines such as `<COMMAND>...`.
        let Err(err) = Cli::try_parse_from(["kore", "run"]) else {
            panic!("expected clap parse error for missing command");
        };
        let body = format_clap_error_body(&err);
        assert!(
            body.contains("<COMMAND>..."),
            "clap error body dropped missing argument details: {body:?}"
        );
    }

    #[test]
    fn daemon_boolish_env_flags_accept_1_and_0() {
        // L3: `BoolishValueParser` accepts `1`/`0`/`true`/`false` for KORE_ALLOW_ROOT/PLAINTEXT.
        let p = clap::builder::BoolishValueParser::new();
        use clap::builder::TypedValueParser as _;
        let cmd = Cli::command();
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("1")).unwrap(), true);
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("0")).unwrap(), false);
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("true")).unwrap(), true);
        assert_eq!(p.parse_ref(&cmd, None, std::ffi::OsStr::new("yes")).unwrap(), true);
        // M1: `kore daemon reap --home <node_id>` parses cleanly alongside `kore daemon --bind ...`.
        assert!(Cli::try_parse_from(["kore", "daemon", "reap", "--home", "node-123", "--json"]).is_ok());
        assert!(Cli::try_parse_from(["kore", "daemon", "--bind", "127.0.0.1:8198"]).is_ok());
    }

    #[test]
    fn multi_transport_cli_flags_and_pair_commands_parse() {
        let c1 = Cli::try_parse_from(["kore", "pair", "--name", "Studio", "--ttl", "5m", "--json"])
            .expect("kore pair");
        assert!(matches!(c1.cmd, Command::Pair { json: true, .. }));

        let c2 = Cli::try_parse_from([
            "kore",
            "hosts",
            "add",
            "kore://pair?addrs=https://192.0.2.10:8198&code=AbCdEf123456",
            "--default",
            "--json",
        ])
        .expect("kore hosts add kore://pair");
        assert!(matches!(
            c2.cmd,
            Command::Hosts {
                action: Some(HostsAction::Add { default: true, json: true, .. })
            }
        ));

        let c3 = Cli::try_parse_from([
            "kore",
            "-S",
            "mosh://alice@192.0.2.10:2222?udp_port=60000:60010",
            "attach",
            "work",
            "--transport",
            "mosh",
        ])
        .expect("kore attach --transport mosh");
        assert!(matches!(c3.cmd, Command::Attach { .. }));

        let c4 = Cli::try_parse_from([
            "kore",
            "daemon",
            "--bind",
            "0.0.0.0:8198",
            "--tls",
            "--tls-san",
            "studio.local",
        ])
        .expect("kore daemon --tls");
        assert!(matches!(c4.cmd, Command::Daemon { tls: true, .. }));
    }
}
