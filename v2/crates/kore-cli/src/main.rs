//! `kore` v2 — Single static Rust binary (Daemon + Relay + Multiplexer CLI).

mod client;
mod skill;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use kore_daemon::{serve as serve_daemon, DaemonConfig};
use kore_proto::auth::generate_token;
use kore_proto::APP_VERSION;
use kore_relay::serve as serve_relay;

use crate::client::KoreClient;

#[derive(Parser)]
#[command(name = "kore", version = APP_VERSION, about = "Kore v2 — Native Rust multi-host terminal multiplexer")]
struct Cli {
    /// Target daemon or relay HTTP base URL
    #[arg(short = 'S', long = "server", env = "KORE_SERVER", default_value = "http://127.0.0.1:8298")]
    server: String,

    /// Bearer authentication token
    #[arg(short = 'T', long = "token", env = "KORE_TOKEN", default_value = "")]
    token: String,

    /// Output JSON where supported
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the native Rust kore-daemon (PTY manager + VT engine + WS v2 + optional Relay tunnel)
    Daemon {
        #[arg(long, default_value = "0.0.0.0:8298")]
        bind: SocketAddr,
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
        /// Static peer daemons (`http://ip:port` or `label=http://ip:port?token=...`)
        #[arg(long = "peer")]
        peers: Vec<String>,
        /// Auto-join a cluster hub daemon (`http://hub-ip:8298`)
        #[arg(long = "join", env = "KORE_JOIN_URL")]
        join: Option<String>,
    },
    /// Run the stateless zero-knowledge kore-relay edge server
    Relay {
        #[arg(long, default_value = "0.0.0.0:8299")]
        bind: SocketAddr,
    },
    /// Create a new persistent terminal block
    New {
        #[arg(short, long)]
        name: Option<String>,
        #[arg(short = 'd', long)]
        cwd: Option<String>,
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// List terminal blocks on the target host
    #[command(alias = "list")]
    Ls,
    /// Attach interactively to a terminal block over binary WS v2 (Ctrl-] to detach)
    Attach {
        block: String,
        /// Route attach through a Relay server to this host_id
        #[arg(long)]
        relay_host: Option<String>,
    },
    /// Send text input to a terminal block
    Send {
        block: String,
        text: String,
        #[arg(long)]
        enter: bool,
    },
    /// Capture screen and/or scrollback text from a terminal block
    Capture {
        block: String,
        #[arg(short = 'n', long, default_value_t = 200)]
        lines: usize,
        #[arg(long)]
        ansi: bool,
        #[arg(long)]
        screen: bool,
    },
    /// Wake a dormant block restored from VtStore checkpoint
    Wake { block: String },
    /// Kill a terminal block and its PTY shim
    Kill { block: String },
    /// List online hosts connected to a Relay server
    Hosts,
    /// Show current Kore environment, host, and server info
    Whoami,
    /// Manage agent skill installation and show the Kore CLI guide
    Skill {
        #[arg(default_value = "show")]
        action: String,
    },
}

fn default_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

fn load_or_create_token(explicit: &str, runtime_dir: &std::path::Path) -> Result<String> {
    if !explicit.trim().is_empty() {
        return Ok(explicit.trim().to_string());
    }
    std::fs::create_dir_all(runtime_dir)?;
    let tok_path = runtime_dir.join("token");
    if let Ok(existing) = std::fs::read_to_string(&tok_path) {
        let t = existing.trim();
        if !t.is_empty() {
            return Ok(t.to_string());
        }
    }
    let tok = generate_token();
    std::fs::write(&tok_path, format!("{tok}\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tok_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(tok)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    let cli = Cli::parse();

    match cli.cmd {
        Command::Daemon {
            bind,
            host_id,
            label,
            runtime_dir,
            relay,
            relay_token,
            peers,
            join,
        } => {
            let rdir = runtime_dir.unwrap_or_else(|| {
                let uid = unsafe { libc::geteuid() };
                PathBuf::from(format!("/tmp/kore-v2-{uid}"))
            });
            let token = load_or_create_token(&cli.token, &rdir)?;
            let hn = default_hostname();
            let hid = host_id.unwrap_or_else(|| hn.clone());
            let lbl = label.unwrap_or_else(|| hid.clone());
            println!("kore-daemon v{APP_VERSION} starting on http://{bind} (host={hid})");
            println!("token: {token}");
            serve_daemon(DaemonConfig {
                bind,
                host_id: hid,
                label: lbl,
                token,
                runtime_dir: rdir,
                relay_url: relay,
                relay_token,
                peers,
                join_url: join,
            })
            .await
        }
        Command::Relay { bind } => {
            let token = if cli.token.trim().is_empty() {
                let t = generate_token();
                println!("generated relay token: {t}");
                t
            } else {
                cli.token.clone()
            };
            println!("kore-relay v{APP_VERSION} listening on http://{bind}");
            serve_relay(bind, token).await
        }
        Command::New { name, cwd, command } => {
            let c = KoreClient::new(cli.server, cli.token)?;
            let cmd = if command.is_empty() { None } else { Some(command) };
            let blk = c.create_block(name, cwd, cmd, None).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&blk)?);
            } else {
                println!("{}  {}  {}", blk.id, blk.name, blk.cwd);
            }
            Ok(())
        }
        Command::Ls => {
            let c = KoreClient::new(cli.server, cli.token)?;
            let (host, blocks) = c.list_blocks().await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&serde_json::json!({"host": host, "blocks": blocks}))?);
            } else {
                println!("HOST {} ({}) — {} block(s)", host.label, host.version, blocks.len());
                for b in blocks {
                    let ag = b
                        .agent
                        .as_ref()
                        .map(|a| format!("[{}:{:?}]", a.provider, a.activity))
                        .unwrap_or_default();
                    println!("  {:<18} {:<10} {:>3}x{:<3} {} {}", b.id, format!("{:?}", b.status), b.size.cols, b.size.rows, b.cwd, ag);
                }
            }
            Ok(())
        }
        Command::Attach { block, relay_host } => {
            let c = KoreClient::new(cli.server, cli.token)?;
            c.attach(&block, relay_host.as_deref()).await
        }
        Command::Send { block, text, enter } => {
            let c = KoreClient::new(cli.server, cli.token)?;
            c.send_input(&block, text, enter).await
        }
        Command::Capture {
            block,
            lines,
            ansi,
            screen,
        } => {
            let c = KoreClient::new(cli.server, cli.token)?;
            let txt = c.capture(&block, lines, ansi, screen).await?;
            print!("{txt}");
            if !txt.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        Command::Wake { block } => {
            let c = KoreClient::new(cli.server, cli.token)?;
            let blk = c.wake_block(&block).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&blk)?);
            } else {
                println!("woken {} (pid={:?})", blk.id, blk.pid);
            }
            Ok(())
        }
        Command::Kill { block } => {
            let c = KoreClient::new(cli.server, cli.token)?;
            c.kill_block(&block).await?;
            if !cli.json {
                println!("killed {block}");
            }
            Ok(())
        }
        Command::Hosts => {
            let c = KoreClient::new(cli.server.clone(), cli.token)?;
            let v = c.relay_hosts(&cli.server).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if let Some(arr) = v["hosts"].as_array() {
                for h in arr {
                    println!(
                        "  {:<20} label={:<16} clients={}",
                        h["host_id"].as_str().unwrap_or(""),
                        h["label"].as_str().unwrap_or(""),
                        h["clients"].as_u64().unwrap_or(0)
                    );
                }
            }
            Ok(())
        }
        Command::Whoami => {
            let env_block = std::env::var("KORE_BLOCK").ok();
            let env_host = std::env::var("KORE_HOST").ok();
            let c = KoreClient::new(cli.server.clone(), cli.token)?;
            let host = c.host_info().await.ok();
            let out = serde_json::json!({
                "server": cli.server,
                "kore_block": env_block,
                "kore_host": env_host,
                "host": host,
            });
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("server: {}", cli.server);
                if let Some(b) = env_block {
                    println!("block:  {b}");
                }
                if let Some(h) = host {
                    println!("host:   {} ({}, {} blocks)", h.label, h.version, h.blocks);
                }
            }
            Ok(())
        }
        Command::Skill { action } => match action.as_str() {
            "show" => {
                skill::show();
                Ok(())
            }
            "status" => {
                skill::status();
                Ok(())
            }
            "install" => skill::install(),
            other => anyhow::bail!("unknown skill action '{other}' (expected show|status|install)"),
        },
    }
}
