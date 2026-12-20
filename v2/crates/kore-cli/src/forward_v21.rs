//! Rex-parity `kore forward` (`new -L/-R`, `ls`/`list`, `close`, `open`, `share`).

use std::io::{self, Write};
use std::net::SocketAddr;
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, Subcommand};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};

use crate::exit::CliExitError;
use crate::v21_rpc::{format_id, format_table, print_json_pretty, validate_cli_target, V21Client};

#[derive(Subcommand, Debug)]
pub enum ForwardAction {
    /// Forward local (`-L`) or remote (`-R`) ports/sockets in the foreground
    New {
        /// Listen locally on `[bind_address:]port` or socket, connect from server (`-L`)
        #[arg(short = 'L', long = "local", value_name = "SPEC")]
        local: Vec<String>,
        /// Listen on server on `[bind_address:]port` or socket, connect locally (`-R`)
        #[arg(short = 'R', long = "remote", value_name = "SPEC")]
        remote: Vec<String>,
        /// Keep tunnel blocks in session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// [Kore-only] Target cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// List active port forwards
    #[command(alias = "list")]
    Ls {
        /// Filter to forwards in session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// List forwards in every session
        #[arg(short = 'A', long = "all")]
        all: bool,
        /// Output forwards as JSON
        #[arg(long)]
        json: bool,
        /// Print forward IDs only, one per line
        #[arg(short = 'q', long = "quiet")]
        quiet: bool,
        /// Show short IDs (--short=false shows full IDs)
        #[arg(
            long,
            default_value_t = true,
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "true",
            action = ArgAction::Set
        )]
        short: bool,
        /// [Kore-only] Target cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Close active port forwards by ID, `--orphaned`, or `--all`
    Close {
        /// Forward IDs to close
        forwards: Vec<String>,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Close every orphaned forward
        #[arg(long)]
        orphaned: bool,
        /// Close every active forward
        #[arg(long)]
        all: bool,
        /// [Kore-only] Target cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Forward a remote URL, `[host:]port`, or terminal block locally and open it
    Open {
        /// Target URL, `[host:]port`, bare port, or terminal block
        target: String,
        /// Local bind address (`*` binds all interfaces)
        #[arg(short = 'b', long = "bind", default_value = "127.0.0.1")]
        bind: String,
        /// Local listen port (0 picks a free port)
        #[arg(short = 'p', long = "port", default_value_t = 0)]
        port: u16,
        /// Use session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// Print the rewritten URL without opening a browser
        #[arg(long = "url-only")]
        url_only: bool,
        /// [Kore-only] Target cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// Share a local URL or `[host:]port` on the server
    Share {
        /// Local URL, `[host:]port`, or bare port to share
        target: String,
        /// Bind address on server (`*` binds all interfaces)
        #[arg(short = 'b', long = "bind", default_value = "127.0.0.1")]
        bind: String,
        /// Listen port on server (0 picks a free port)
        #[arg(short = 'p', long = "port", default_value_t = 0)]
        port: u16,
        /// Keep forward in session SESSION
        #[arg(short = 's', long = "session")]
        session: Option<String>,
        /// [Kore-only] Target cluster node IP
        #[arg(long)]
        node: Option<String>,
    },
    /// [Kore-only] Legacy daemon TCP tunnel add
    #[command(hide = true)]
    Add {
        listen_port: u16,
        target: String,
        #[arg(long)]
        node: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// [Kore-only] Legacy daemon TCP tunnel remove
    #[command(hide = true)]
    Rm {
        id: String,
        #[arg(long)]
        node: Option<String>,
    },
}

// ---------------------------------------------------------------------------
// Rex Forward Spec Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardEndpoint {
    Tcp { host: String, port: u16 },
    Unix(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedForwardSpec {
    pub listen: ForwardEndpoint,
    pub connect: ForwardEndpoint,
}

fn bad_spec_err(raw: &str) -> anyhow::Error {
    CliExitError::usage(format!(
        "forward {raw:?}: want [bind_address:]port:host:hostport, [bind_address:]port:socket, socket:host:hostport or socket:socket"
    ))
    .into()
}

fn normalize_bind_host(h: &str) -> String {
    match h.trim() {
        "" => "127.0.0.1".into(),
        "*" => "0.0.0.0".into(),
        other => other.trim_start_matches('[').trim_end_matches(']').to_string(),
    }
}

/// Parse a Rex `-L` / `-R` forward spec.
///
/// Supported forms:
/// - `port:host:hostport`
/// - `bind_address:port:host:hostport`
/// - `[bind_address:]port:/unix/socket`
/// - `/unix/socket:host:hostport`
/// - `/unix/socket:/unix/socket`
pub fn parse_forward_spec(raw: &str) -> Result<ParsedForwardSpec> {
    let parts: Vec<&str> = raw.split(':').collect();
    let is_sock = |s: &str| s.contains('/');
    let parse_port = |s: &str| -> Option<u16> {
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse::<u16>().ok()
    };

    match parts.as_slice() {
        // `socket:socket` or `port:socket`
        [a, b] if is_sock(b) => {
            let listen = if is_sock(a) {
                ForwardEndpoint::Unix((*a).to_string())
            } else if let Some(p) = parse_port(a) {
                ForwardEndpoint::Tcp {
                    host: "127.0.0.1".into(),
                    port: p,
                }
            } else {
                return Err(bad_spec_err(raw));
            };
            Ok(ParsedForwardSpec {
                listen,
                connect: ForwardEndpoint::Unix((*b).to_string()),
            })
        }
        // `bind:port:socket` or `socket:host:port` or `port:host:port`
        [a, b, c] => {
            if is_sock(c) {
                let Some(p) = parse_port(b) else {
                    return Err(bad_spec_err(raw));
                };
                return Ok(ParsedForwardSpec {
                    listen: ForwardEndpoint::Tcp {
                        host: normalize_bind_host(a),
                        port: p,
                    },
                    connect: ForwardEndpoint::Unix((*c).to_string()),
                });
            }
            let Some(cp) = parse_port(c) else {
                return Err(bad_spec_err(raw));
            };
            if b.is_empty() || is_sock(b) {
                return Err(bad_spec_err(raw));
            }
            if is_sock(a) {
                return Ok(ParsedForwardSpec {
                    listen: ForwardEndpoint::Unix((*a).to_string()),
                    connect: ForwardEndpoint::Tcp {
                        host: (*b).to_string(),
                        port: cp,
                    },
                });
            }
            let Some(lp) = parse_port(a) else {
                return Err(bad_spec_err(raw));
            };
            Ok(ParsedForwardSpec {
                listen: ForwardEndpoint::Tcp {
                    host: "127.0.0.1".into(),
                    port: lp,
                },
                connect: ForwardEndpoint::Tcp {
                    host: (*b).to_string(),
                    port: cp,
                },
            })
        }
        // `bind_address:port:host:hostport`
        [a, b, c, d] => {
            if is_sock(a) || is_sock(c) || c.is_empty() {
                return Err(bad_spec_err(raw));
            }
            let (Some(lp), Some(cp)) = (parse_port(b), parse_port(d)) else {
                return Err(bad_spec_err(raw));
            };
            Ok(ParsedForwardSpec {
                listen: ForwardEndpoint::Tcp {
                    host: normalize_bind_host(a),
                    port: lp,
                },
                connect: ForwardEndpoint::Tcp {
                    host: (*c).to_string(),
                    port: cp,
                },
            })
        }
        _ => Err(bad_spec_err(raw)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTargetUrl {
    pub is_url: bool,
    pub scheme: String,
    pub target_host: String,
    pub target_port: u16,
    pub suffix: String, // path + query + fragment
}

pub fn parse_open_or_share_target(raw: &str) -> Option<ParsedTargetUrl> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 1. Bare port (`8080`)
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let port = trimmed.parse::<u16>().ok()?;
        if port == 0 {
            return None;
        }
        return Some(ParsedTargetUrl {
            is_url: false,
            scheme: "http".into(),
            target_host: "127.0.0.1".into(),
            target_port: port,
            suffix: String::new(),
        });
    }
    // 2. URL with scheme (`http://127.0.0.1:8080/hello`)
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.is_empty()
            || !scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
        {
            return None;
        }
        let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..split_at];
        let suffix = rest[split_at..].to_string();
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        let default_port = match scheme.to_ascii_lowercase().as_str() {
            "http" | "ws" => Some(80u16),
            "https" | "wss" => Some(443u16),
            "postgres" | "postgresql" => Some(5432u16),
            "redis" => Some(6379u16),
            _ => None,
        };
        let (host, port) = if let Some((h, p)) = split_host_port(hostport) {
            (h, p)
        } else {
            let p = default_port?;
            (hostport.trim_start_matches('[').trim_end_matches(']').to_string(), p)
        };
        if host.is_empty() {
            return None;
        }
        return Some(ParsedTargetUrl {
            is_url: true,
            scheme: scheme.to_string(),
            target_host: host,
            target_port: port,
            suffix,
        });
    }
    // 3. `host:port`
    if let Some((h, p)) = split_host_port(trimmed) {
        if !h.is_empty() && !h.contains('/') {
            return Some(ParsedTargetUrl {
                is_url: false,
                scheme: "http".into(),
                target_host: h,
                target_port: p,
                suffix: String::new(),
            });
        }
    }
    None
}

fn split_host_port(s: &str) -> Option<(String, u16)> {
    let (h, p) = s.rsplit_once(':')?;
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port = p.parse::<u16>().ok()?;
    let clean_h = h.trim().trim_start_matches('[').trim_end_matches(']');
    if clean_h.is_empty() {
        return None;
    }
    Some((clean_h.to_string(), port))
}

fn format_rewritten_url(parsed: &ParsedTargetUrl, bind_host: &str, bound_port: u16, for_share: bool) -> String {
    let display_host = match bind_host {
        "127.0.0.1" | "localhost" | "::1" => "localhost".to_string(),
        "0.0.0.0" | "*" => "localhost".to_string(),
        other => other.to_string(),
    };
    if parsed.is_url || !for_share {
        format!("{}://{display_host}:{bound_port}{}", parsed.scheme, parsed.suffix)
    } else {
        format!("{display_host}:{bound_port}")
    }
}

// ---------------------------------------------------------------------------
// Dispatch & Handlers
// ---------------------------------------------------------------------------

pub async fn dispatch_forward(v21: &V21Client, action: ForwardAction) -> Result<()> {
    match action {
        ForwardAction::New {
            local,
            remote,
            session,
            node,
        } => cmd_forward_new(v21, &local, &remote, session.as_deref(), node.as_deref()).await,
        ForwardAction::Ls {
            session,
            all,
            json,
            quiet,
            short,
            node,
        } => cmd_forward_ls(v21, session.as_deref(), all, json, quiet, short, node.as_deref()).await,
        ForwardAction::Close {
            forwards,
            session,
            orphaned,
            all,
            node,
        } => {
            cmd_forward_close(
                v21,
                &forwards,
                session.as_deref(),
                orphaned,
                all,
                node.as_deref(),
            )
            .await
        }
        ForwardAction::Open {
            target,
            bind,
            port,
            session,
            url_only,
            node,
        } => {
            cmd_forward_open(
                v21,
                &target,
                &bind,
                port,
                session.as_deref(),
                url_only,
                node.as_deref(),
            )
            .await
        }
        ForwardAction::Share {
            target,
            bind,
            port,
            session,
            node,
        } => {
            cmd_forward_share(
                v21,
                &target,
                &bind,
                port,
                session.as_deref(),
                node.as_deref(),
            )
            .await
        }
        ForwardAction::Add {
            listen_port,
            target,
            node,
            json,
        } => {
            crate::forward_cmds::cmd_forward_add(
                v21.raw_client(),
                listen_port,
                &target,
                node.as_deref(),
                json,
            )
            .await
        }
        ForwardAction::Rm { id, node } => {
            crate::forward_cmds::cmd_forward_rm(v21.raw_client(), &id, node.as_deref(), false).await
        }
    }
}

async fn cmd_forward_new(
    v21: &V21Client,
    local_specs: &[String],
    remote_specs: &[String],
    session: Option<&str>,
    node: Option<&str>,
) -> Result<()> {
    if local_specs.is_empty() && remote_specs.is_empty() {
        return Err(CliExitError::usage("specify at least one -L or -R forward").into());
    }

    // Validate all specs BEFORE contacting the server (Rex exit 2).
    let mut parsed_local = Vec::with_capacity(local_specs.len());
    for raw in local_specs {
        parsed_local.push((raw.as_str(), parse_forward_spec(raw)?));
    }
    let mut parsed_remote = Vec::with_capacity(remote_specs.len());
    for raw in remote_specs {
        parsed_remote.push((raw.as_str(), parse_forward_spec(raw)?));
    }

    // Validate session exists (Rex exit 3 when session does not exist).
    let _sess = v21.resolve_session(session).await?;

    let mut created_ids: Vec<String> = Vec::new();
    let mut proxy_handles = Vec::new();

    for (_, spec) in &parsed_local {
        match (&spec.listen, &spec.connect) {
            (
                ForwardEndpoint::Tcp { host: lh, port: lp },
                ForwardEndpoint::Tcp { host: ch, port: cp },
            ) => {
                // Register tunnel in daemon if listening on 127.0.0.1 and port != 0,
                // or bind locally and proxy directly.
                if *lp > 0 && (lh == "127.0.0.1" || lh == "localhost") {
                    let resp = v21
                        .raw_client()
                        .tunnels_add(*lp, ch, *cp, node)
                        .await?;
                    if let Some(id) = resp["tunnel"]["id"]
                        .as_str()
                        .or_else(|| resp["id"].as_str())
                    {
                        created_ids.push(id.to_string());
                    }
                } else {
                    let bind_addr = format!("{lh}:{lp}");
                    let listener = TcpListener::bind(&bind_addr).await.map_err(|e| {
                        CliExitError::runtime(format!("bind local forward {bind_addr}: {e}"))
                    })?;
                    let target = format!("{ch}:{cp}");
                    proxy_handles.push(spawn_tcp_proxy(listener, target));
                }
            }
            _ => {
                return Err(CliExitError::runtime(
                    "Unix socket forwarding requires v2.1 M4 tunnel data streams",
                )
                .into());
            }
        }
    }

    for (_, spec) in &parsed_remote {
        match (&spec.listen, &spec.connect) {
            (
                ForwardEndpoint::Tcp { port: lp, .. },
                ForwardEndpoint::Tcp { host: ch, port: cp },
            ) => {
                let effective_lp = if *lp == 0 { pick_free_port()? } else { *lp };
                let resp = v21
                    .raw_client()
                    .tunnels_add(effective_lp, ch, *cp, node)
                    .await?;
                if let Some(id) = resp["tunnel"]["id"]
                    .as_str()
                    .or_else(|| resp["id"].as_str())
                {
                    created_ids.push(id.to_string());
                }
            }
            _ => {
                return Err(CliExitError::runtime(
                    "Unix socket forwarding requires v2.1 M4 tunnel data streams",
                )
                .into());
            }
        }
    }

    // Run in foreground until Ctrl-C/SIGTERM or until all daemon tunnels are closed via `forward close`.
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    loop {
        let term_fut = async {
            if let Some(ref mut s) = sigterm {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = term_fut => break,
            _ = poll.tick(), if !created_ids.is_empty() => {
                if let Ok(resp) = v21.raw_client().tunnels_list(node).await {
                    let live: std::collections::HashSet<&str> = resp["tunnels"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|t| t["id"].as_str()).collect())
                        .unwrap_or_default();
                    if created_ids.iter().all(|id| !live.contains(id.as_str())) {
                        break;
                    }
                }
            }
        }
    }

    for h in proxy_handles {
        h.abort();
    }
    for id in &created_ids {
        let _ = v21.raw_client().tunnels_rm(id, node).await;
    }
    Ok(())
}

async fn cmd_forward_ls(
    v21: &V21Client,
    session: Option<&str>,
    _all: bool,
    json_out: bool,
    quiet: bool,
    short: bool,
    node: Option<&str>,
) -> Result<()> {
    let resolved_sid = if let Some(sq) = session {
        let st = v21.resolve_session(Some(sq)).await?;
        st.session_id.map(|s| s.0)
    } else {
        None
    };

    let resp = v21.raw_client().tunnels_list(node).await?;
    let tunnels = resp["tunnels"].as_array().cloned().unwrap_or_default();

    let mut forwards_json: Vec<Value> = Vec::with_capacity(tunnels.len());
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(tunnels.len());
    let mut ids: Vec<String> = Vec::with_capacity(tunnels.len());

    for t in &tunnels {
        let id = t["id"].as_str().unwrap_or("").to_string();
        let lp = t["listen_port"].as_u64().unwrap_or(0);
        let th = t["target_host"].as_str().unwrap_or("127.0.0.1");
        let tp = t["target_port"].as_u64().unwrap_or(0);
        let active = t["active"].as_bool().unwrap_or(true);
        let state = if active { "active" } else { "orphaned" };
        let listen = format!("127.0.0.1:{lp}");
        let connect = format!("{th}:{tp}");
        let conns = t["connections"].as_u64().unwrap_or(0);
        let sess_id = resolved_sid.clone().unwrap_or_default();

        ids.push(id.clone());
        forwards_json.push(json!({
            "session_id": sess_id,
            "block_id": id,
            "state": state,
            "direction": "local",
            "client": "",
            "client_label": "-",
            "listen": listen,
            "connect": connect,
            "connections": conns,
        }));
        rows.push(vec![
            state.into(),
            format_id(&id, short),
            "client -> server".into(),
            "-".into(),
            listen,
            connect,
            conns.to_string(),
        ]);
    }

    if json_out {
        print_json_pretty(&json!({ "forwards": forwards_json }))?;
        return Ok(());
    }
    if quiet {
        for id in ids {
            println!("{id}");
        }
        return Ok(());
    }
    print!(
        "{}",
        format_table(
            &["STATE", "ID", "DIRECTION", "CLIENT", "LISTEN", "CONNECT", "CONNS"],
            &rows
        )
    );
    Ok(())
}

async fn cmd_forward_close(
    v21: &V21Client,
    forwards: &[String],
    session: Option<&str>,
    orphaned: bool,
    all: bool,
    node: Option<&str>,
) -> Result<()> {
    if forwards.is_empty() && !orphaned && !all {
        return Err(
            CliExitError::usage("specify forward ID(s), --orphaned, or --all").into(),
        );
    }
    for f in forwards {
        validate_cli_target(f)?;
    }
    if let Some(sq) = session {
        let _ = v21.resolve_session(Some(sq)).await?;
    }

    let resp = v21.raw_client().tunnels_list(node).await?;
    let tunnels = resp["tunnels"].as_array().cloned().unwrap_or_default();

    let mut to_close: Vec<String> = Vec::new();
    if all {
        for t in &tunnels {
            if let Some(id) = t["id"].as_str() {
                to_close.push(id.to_string());
            }
        }
    } else if orphaned {
        for t in &tunnels {
            if !t["active"].as_bool().unwrap_or(true) {
                if let Some(id) = t["id"].as_str() {
                    to_close.push(id.to_string());
                }
            }
        }
    } else {
        // Resolve every forward ID before closing any (Rex exit 3 on unknown forward).
        for q in forwards {
            let q_low = q.to_ascii_lowercase();
            let matches: Vec<&str> = tunnels
                .iter()
                .filter_map(|t| t["id"].as_str())
                .filter(|id| *id == q || id.to_ascii_lowercase().ends_with(&q_low))
                .collect();
            match matches.as_slice() {
                [] => {
                    return Err(CliExitError::not_found(format!(
                        "block target {q:?} not found"
                    ))
                    .into());
                }
                [one] => to_close.push((*one).to_string()),
                _ => {
                    return Err(CliExitError::not_found(format!(
                        "block target {q:?} is ambiguous"
                    ))
                    .into());
                }
            }
        }
    }

    for id in to_close {
        let _ = v21.raw_client().tunnels_rm(&id, node).await?;
    }
    Ok(())
}

async fn cmd_forward_open(
    v21: &V21Client,
    target: &str,
    bind: &str,
    port: u16,
    session: Option<&str>,
    url_only: bool,
    _node: Option<&str>,
) -> Result<()> {
    let Some(parsed) = parse_open_or_share_target(target) else {
        // Resolve as terminal block (Rex: unknown block -> exit 3).
        let _bt = v21.resolve_block(session, None, Some(target)).await?;
        return Err(CliExitError::runtime(
            "inspecting listening ports of a terminal block requires v2.1 M4 (`kore.terminal.ports`)",
        )
        .into());
    };

    let bind_host = normalize_bind_host(bind);
    let listener = TcpListener::bind(format!("{bind_host}:{port}"))
        .await
        .map_err(|e| CliExitError::runtime(format!("bind {bind_host}:{port}: {e}")))?;
    let bound_port = listener.local_addr()?.port();
    let rewritten = format_rewritten_url(&parsed, &bind_host, bound_port, false);

    // Arm interrupt handlers BEFORE printing the URL so callers signalling immediately
    // after reading stdout never race against signal registration.
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    let handle = spawn_tcp_proxy(
        listener,
        format!("{}:{}", parsed.target_host, parsed.target_port),
    );

    println!("{rewritten}");
    let _ = io::stdout().flush();

    if !url_only {
        launch_browser(&rewritten);
    }

    wait_for_armed_interrupt(&mut sigint, &mut sigterm).await;
    handle.abort();
    Ok(())
}

async fn cmd_forward_share(
    v21: &V21Client,
    target: &str,
    bind: &str,
    port: u16,
    session: Option<&str>,
    node: Option<&str>,
) -> Result<()> {
    let Some(parsed) = parse_open_or_share_target(target) else {
        return Err(CliExitError::usage(format!(
            "invalid share target {target:?}; expected URL, [host:]port, or port"
        ))
        .into());
    };
    if let Some(sq) = session {
        let _ = v21.resolve_session(Some(sq)).await?;
    }

    let bind_host = normalize_bind_host(bind);
    let listen_port = if port == 0 { pick_free_port()? } else { port };
    let resp = v21
        .raw_client()
        .tunnels_add(listen_port, &parsed.target_host, parsed.target_port, node)
        .await?;
    let tunnel_id = resp["tunnel"]["id"]
        .as_str()
        .or_else(|| resp["id"].as_str())
        .map(String::from);
    let actual_port = resp["tunnel"]["listen_port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(listen_port);

    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    let rewritten = format_rewritten_url(&parsed, &bind_host, actual_port, true);
    println!("{rewritten}");
    let _ = io::stdout().flush();

    wait_for_armed_interrupt(&mut sigint, &mut sigterm).await;
    if let Some(id) = tunnel_id {
        let _ = v21.raw_client().tunnels_rm(&id, node).await;
    }
    Ok(())
}

fn pick_free_port() -> Result<u16> {
    let l = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| CliExitError::runtime(format!("allocate ephemeral port: {e}")))?;
    Ok(l.local_addr()?.port())
}

fn spawn_tcp_proxy(listener: TcpListener, target_addr: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((mut inbound, _peer)) = listener.accept().await {
            let dst = target_addr.clone();
            tokio::spawn(async move {
                if let Ok(mut outbound) = TcpStream::connect(&dst).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    })
}

async fn wait_for_armed_interrupt(
    sigint: &mut Option<tokio::signal::unix::Signal>,
    sigterm: &mut Option<tokio::signal::unix::Signal>,
) {
    let int_fut = async {
        if let Some(ref mut s) = sigint {
            s.recv().await;
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    };
    let term_fut = async {
        if let Some(ref mut s) = sigterm {
            s.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        _ = int_fut => {}
        _ = term_fut => {}
    }
}

fn launch_browser(url: &str) {
    if let Ok(browser_env) = std::env::var("BROWSER") {
        for entry in browser_env.split(':').map(str::trim).filter(|s| !s.is_empty()) {
            let cmd = if entry.contains("%s") {
                entry.replace("%s", url)
            } else {
                format!("{entry} '{url}'")
            };
            if std::process::Command::new("/bin/sh")
                .args(["-c", &cmd])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

#[allow(dead_code)]
fn _assert_socket_addr_used(_a: SocketAddr) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{classify_error, EXIT_USAGE};

    #[test]
    fn forward_spec_parser_matches_rex_forms_and_errors() {
        assert_eq!(
            parse_forward_spec("8080:127.0.0.1:3000").unwrap(),
            ParsedForwardSpec {
                listen: ForwardEndpoint::Tcp {
                    host: "127.0.0.1".into(),
                    port: 8080,
                },
                connect: ForwardEndpoint::Tcp {
                    host: "127.0.0.1".into(),
                    port: 3000,
                },
            }
        );
        assert_eq!(
            parse_forward_spec("*:8080:127.0.0.1:3000").unwrap().listen,
            ForwardEndpoint::Tcp {
                host: "0.0.0.0".into(),
                port: 8080,
            }
        );
        assert_eq!(
            parse_forward_spec("/tmp/a.sock:127.0.0.1:9000").unwrap().listen,
            ForwardEndpoint::Unix("/tmp/a.sock".into())
        );
        assert_eq!(
            parse_forward_spec("8080:/var/run/app.sock").unwrap().connect,
            ForwardEndpoint::Unix("/var/run/app.sock".into())
        );
        let bad = parse_forward_spec("not-a-spec").unwrap_err();
        assert_eq!(classify_error(&bad), EXIT_USAGE);
        assert!(bad
            .to_string()
            .contains("want [bind_address:]port:host:hostport"));
    }

    #[test]
    fn open_and_share_url_rewrite_matches_rex() {
        let p = parse_open_or_share_target("http://127.0.0.1:8080/hello?x=1").unwrap();
        assert_eq!(
            format_rewritten_url(&p, "127.0.0.1", 45587, false),
            "http://localhost:45587/hello?x=1"
        );
        let p2 = parse_open_or_share_target("3000").unwrap();
        assert_eq!(
            format_rewritten_url(&p2, "127.0.0.1", 43083, true),
            "localhost:43083"
        );
        assert!(parse_open_or_share_target("my-block").is_none());
    }
}
