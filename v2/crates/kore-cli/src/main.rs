//! `kore` v2 — Single static Rust binary (Daemon + Relay + Full REX-Parity Multiplexer CLI).

mod client;
mod commands;
mod exit;
mod hooks;
mod hosts;
mod layout_cmds;
mod net_cmds;
mod skill;
mod ws;

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, CommandFactory, Parser, Subcommand, ValueEnum};
use kore_daemon::{serve as serve_daemon, DaemonConfig};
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

    /// Start a missing local server automatically when connecting locally
    #[arg(long, default_value_t = true, action = ArgAction::Set, global = true)]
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

    /// Output JSON where supported
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the native Rust kore-daemon (default: local 0600 UDS only; pass --bind for TCP)
    Daemon {
        /// Optional TCP bind address (omitted = local UDS only; non-loopback requires --allow-plaintext until TLS)
        #[arg(long)]
        bind: Option<SocketAddr>,
        /// Allow plaintext HTTP/WS on a non-loopback --bind address
        #[arg(long, env = "KORE_ALLOW_PLAINTEXT")]
        allow_plaintext: bool,
        /// Allow running PTY shells as root (uid 0)
        #[arg(long, env = "KORE_ALLOW_ROOT")]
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
        #[arg(short, long)] name: Option<String>,
        #[arg(short = 'd', long)] cwd: Option<String>,
        #[arg(long)] node: Option<String>,
        /// Extra environment variable(s) (`KEY=VAL`, repeatable)
        #[arg(short = 'e', long = "env", value_name = "KEY=VAL")]
        env: Vec<String>,
        #[arg(long)] ephemeral: bool,
        #[arg(last = true)] command: Vec<String>,
    },
    /// List terminal blocks on the target host
    #[command(alias = "list")]
    Ls {
        #[arg(long)] node: Option<String>,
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
        #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Attach interactively to a terminal block over unified WS v2 (Ctrl-] to detach)
    Attach {
        target: String,
        #[arg(long)] relay_host: Option<String>,
        #[arg(long)] node: Option<String>,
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
    Layout,
    /// Copy files to/from a remote host (:remote/path local/path or local/path :remote/path)
    Cp { src: String, dst: String, #[arg(long)] node: Option<String> },
    /// Manage real TCP port forwards on the target host
    #[command(alias = "fwd")]
    Forward { #[command(subcommand)] action: Option<ForwardAction> },
    /// Broadcast an open-url event to connected browser/workbench clients
    Open { url: String },
    /// Stream live WS v2 `events_sub` JSON lines until Ctrl-C
    Events,
    /// Wait for a terminal block to exit and exit with its child exit code
    Wait {
        target: String,
        /// Maximum duration to wait (e.g. 30s, 5m)
        #[arg(long = "for", alias = "wait-timeout")]
        wait_for: Option<String>,
        #[arg(long)]
        node: Option<String>,
    },
    /// Send a raw REST request to any daemon endpoint (e.g. `kore api GET /api/v2/roster`)
    Api { method: String, path: String, #[arg(short = 'd', long)] data: Option<String> },
    /// Manage ~/.config/kore/hosts.json and query cluster/relay hosts
    Hosts { #[command(subcommand)] action: Option<HostsAction> },
    /// Show resolved server, Kore environment variables, and target host info
    Whoami,
    /// Show, inspect, setup, or remove agent skill stubs and SessionStart hooks
    Skill { #[command(subcommand)] action: Option<SkillAction> },
    /// Print version information
    Version,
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
enum ForwardAction {
    /// List active TCP tunnels
    List {
        #[arg(long)]
        node: Option<String>,
    },
    /// Create a TCP tunnel (`127.0.0.1:<listen_port>` -> `<target_host:port>`)
    Add {
        listen_port: u16,
        target: String,
        #[arg(long)]
        node: Option<String>,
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
    List,
    /// Add or update a host alias in ~/.config/kore/hosts.json
    Add {
        alias: String,
        url: String,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        node_ip: Option<String>,
        #[arg(long)]
        default: bool,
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
    Status,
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

fn load_or_create_token(explicit: Option<&str>, runtime_dir: &std::path::Path) -> Result<String> {
    // Always verify/create private 0700 runtime directory before touching secrets.
    kore_proto::fs_sec::ensure_private_dir(runtime_dir)?;
    if let Some(t) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(t.to_string());
    }
    let tok_path = runtime_dir.join("token");
    if tok_path.exists() {
        kore_proto::fs_sec::verify_private_file(&tok_path)?;
        let existing = std::fs::read_to_string(&tok_path)?;
        let t = existing.trim();
        if !t.is_empty() {
            return Ok(t.to_string());
        }
        anyhow::bail!("token file {} is empty", tok_path.display());
    }
    let tok = generate_token();
    kore_proto::fs_sec::write_private_file_new(&tok_path, format!("{tok}\n").as_bytes())?;
    Ok(tok)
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

fn try_autostart_local_daemon(runtime_dir: &std::path::Path) -> Option<PathBuf> {
    let sock_path = runtime_dir.join("daemon.sock");
    if kore_proto::fs_sec::ensure_private_dir(runtime_dir).is_err() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon")
        .arg("--runtime-dir")
        .arg(runtime_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                let _ = libc::setsid();
                Ok(())
            });
        }
    }
    if cmd.spawn().is_err() {
        return None;
    }
    for _ in 0..50 {
        #[cfg(unix)]
        if std::os::unix::net::UnixStream::connect(&sock_path).is_ok() {
            return Some(sock_path);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

fn make_client(
    server: Option<&str>,
    client_target: Option<&str>,
    token: Option<&str>,
    node_override: Option<&str>,
    timeout: Duration,
    autostart: bool,
) -> Result<(KoreClient, ResolvedTarget)> {
    let cfg = HostsConfig::load_default();
    let mut resolved = resolve_target(server, token, node_override, &cfg);
    if resolved.source == "fallback" {
        let rdir = default_runtime_dir();
        if autostart {
            if let Some(sock) = try_autostart_local_daemon(&rdir) {
                resolved.server = format!("unix://{}", sock.display());
                resolved.source = "uds:autostart".into();
            }
        } else {
            let sock = rdir.join("daemon.sock");
            resolved.server = format!("unix://{}", sock.display());
            resolved.source = "uds:default".into();
        }
    }
    let client = KoreClient::with_options(
        resolved.server.clone(),
        resolved.token.clone(),
        resolved.node_ip.clone(),
        client_target.map(String::from),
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

#[tokio::main]
async fn main() {
    if let Err(err) = run_main().await {
        eprintln!("{} {err:#}", format_error_prefix());
        std::process::exit(exit::classify_error(&err));
    }
}

async fn run_main() -> Result<()> {
    let Cli {
        server,
        client: client_target,
        token,
        autostart,
        timeout,
        color,
        verbose,
        json,
        cmd,
    } = Cli::parse();
    let is_server = matches!(cmd, Command::Daemon { .. } | Command::Relay { .. });
    init_tracing(is_server, verbose, color);
    let req_timeout = exit::parse_duration(&timeout)?;

    let srv = server.as_deref();
    let cli_tgt = client_target.as_deref();
    let tok = token.as_deref();

    match cmd {
        Command::Daemon {
            bind,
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
            if let Some(addr) = bind {
                if !addr.ip().is_loopback() && !allow_plaintext {
                    return Err(CliExitError::usage(format!(
                        "refusing plaintext non-loopback listener {addr} without TLS; bind loopback, omit --bind for local UDS only, or pass --allow-plaintext (KORE_ALLOW_PLAINTEXT=1)"
                    ))
                    .into());
                }
            }
            let rdir = runtime_dir.unwrap_or_else(default_runtime_dir);
            let daemon_token = load_or_create_token(tok, &rdir)?;
            let tok_path = rdir.join("token");
            let hn = default_hostname();
            let hid = host_id.unwrap_or(hn);
            let lbl = label.unwrap_or_else(|| hid.clone());
            if let Some(addr) = bind {
                eprintln!(
                    "kore-daemon v{APP_VERSION} starting on http://{addr} + unix://{}/daemon.sock (host={hid}, token_file={})",
                    rdir.display(),
                    tok_path.display()
                );
            } else {
                eprintln!(
                    "kore-daemon v{APP_VERSION} starting local-only on unix://{}/daemon.sock (host={hid})",
                    rdir.display()
                );
            }
            serve_daemon(DaemonConfig {
                bind,
                host_id: hid,
                label: lbl,
                token: daemon_token,
                runtime_dir: rdir,
                relay_url: relay,
                relay_token,
                peers,
                join_url: join,
            })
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
        Command::New { name, cwd, node, env, ephemeral, command } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_new(&c, name, cwd, node.as_deref(), &env, ephemeral, command, json).await
        }
        Command::Ls { node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_ls(&c, node.as_deref(), json).await
        }
        Command::Run { cwd, name, node, env, wait, keep, ephemeral, command } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            let code = commands::cmd_run(&c, name, cwd, node.as_deref(), &env, wait, keep, ephemeral, command, json).await?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Attach { target, relay_host, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            ws::attach(&c, &target, node.as_deref(), relay_host.as_deref()).await
        }
        Command::Send { target, text, enter, raw, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_send(&c, &target, text, enter, raw, node.as_deref(), json).await
        }
        Command::SendKey { target, keys, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_send_key(&c, &target, &keys, node.as_deref(), json).await
        }
        Command::Capture { target, lines, ansi, screen, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_capture(&c, &target, lines, ansi, screen, node.as_deref(), json).await
        }
        Command::Wake { target, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_wake(&c, &target, node.as_deref(), json).await
        }
        Command::Kill { target, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            commands::cmd_kill(&c, &target, node.as_deref(), json).await
        }
        Command::Split(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, args.node.as_deref(), req_timeout, autostart)?;
            layout_cmds::cmd_split(&c, args, json).await
        }
        Command::Focus(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            layout_cmds::cmd_focus(&c, args, json).await
        }
        Command::Zoom(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            layout_cmds::cmd_zoom(&c, args, json).await
        }
        Command::Move(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            layout_cmds::cmd_move(&c, args, json).await
        }
        Command::Swap(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            layout_cmds::cmd_swap(&c, args, json).await
        }
        Command::Resize(args) => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            layout_cmds::cmd_resize(&c, args, json).await
        }
        Command::Layout => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            layout_cmds::cmd_layout(&c, json).await
        }
        Command::Cp { src, dst, node } => {
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            net_cmds::cmd_cp(&c, &src, &dst, node.as_deref(), json).await
        }
        Command::Forward { action } => match action.unwrap_or(ForwardAction::List { node: None }) {
            ForwardAction::List { node } => {
                let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
                net_cmds::cmd_forward_list(&c, node.as_deref(), json).await
            }
            ForwardAction::Add { listen_port, target, node } => {
                let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
                net_cmds::cmd_forward_add(&c, listen_port, &target, node.as_deref(), json).await
            }
            ForwardAction::Rm { id, node } => {
                let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
                net_cmds::cmd_forward_rm(&c, &id, node.as_deref(), json).await
            }
        },
        Command::Open { url } => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            net_cmds::cmd_open(&c, &url, json).await
        }
        Command::Events => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            ws::stream_events(&c).await
        }
        Command::Wait { target, wait_for, node } => {
            let wait_dur = match wait_for {
                Some(raw) => Some(exit::parse_duration(&raw)?),
                None => None,
            };
            let (c, _) = make_client(srv, cli_tgt, tok, node.as_deref(), req_timeout, autostart)?;
            let code = ws::wait_block(&c, &target, node.as_deref(), wait_dur, false).await?;
            if json {
                if code == 0 {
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
                            "exit_code": code,
                            "error": format!("exit status {code}"),
                        }))?
                    );
                }
            }
            if code != 0 {
                eprintln!("{} exit status {code}", format_error_prefix());
                std::process::exit(code);
            }
            Ok(())
        }
        Command::Api { method, path, data } => {
            let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            net_cmds::cmd_api(&c, &method, &path, data.as_deref()).await
        }
        Command::Hosts { action } => match action.unwrap_or(HostsAction::List) {
            HostsAction::List => {
                let cfg = HostsConfig::load_default();
                let (c, _) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
                net_cmds::cmd_hosts_list(&c, &cfg, json).await
            }
            HostsAction::Add { alias, url, token: host_tok, node_ip, default } => {
                let mut cfg = HostsConfig::load_default();
                net_cmds::cmd_hosts_add(&mut cfg, alias, url, host_tok, node_ip, default, json)
            }
            HostsAction::Rm { alias } => {
                let mut cfg = HostsConfig::load_default();
                net_cmds::cmd_hosts_rm(&mut cfg, &alias, json)
            }
            HostsAction::Default { alias } => {
                let mut cfg = HostsConfig::load_default();
                net_cmds::cmd_hosts_default(&mut cfg, &alias, json)
            }
        },
        Command::Whoami => {
            let (c, resolved) = make_client(srv, cli_tgt, tok, None, req_timeout, autostart)?;
            net_cmds::cmd_whoami(&c, &resolved, json).await
        }
        Command::Skill { action } => match action.unwrap_or(SkillAction::Show) {
            SkillAction::Show => {
                skill::show();
                Ok(())
            }
            SkillAction::Status => {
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
        Command::Version => {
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
            let mut cur = Cli::command();
            let mut matched = true;
            for seg in &topic {
                if let Some(sub) = cur.find_subcommand(seg).cloned() {
                    cur = sub;
                } else {
                    matched = false;
                    break;
                }
            }
            if matched && !topic.is_empty() {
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
