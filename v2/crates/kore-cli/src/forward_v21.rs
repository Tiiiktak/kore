//! Rex-parity `kore forward` (`new -L/-R`, `ls`/`list`, `close`, `open`, `share`).

use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::{ArgAction, Subcommand};
use kore_proto::object_model::{
    BlockCloseRequest, BlockId, BlockMethodRequest, CliCommand, Empty, ListBlocksResponse,
    NewBlockRequest, NewBlockResponse, SessionId, SessionListResponse, SessionRequest,
};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message as WsMsg;

use crate::client::KoreClient;
use crate::exit::CliExitError;
use crate::v21_rpc::{format_id, format_table, print_json_pretty, V21Client};
use crate::ws::{connect_data_ws, WsSink, WsStream};

const TUNNEL_CREATOR: &str = "com.superlogical.tunnel";
const TUNNEL_DIAL_FLAVOR: &str = "com.superlogical.tunnel.dial";
const TUNNEL_LISTEN_FLAVOR: &str = "com.superlogical.tunnel.listen";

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
    },
    /// List active port forwards
    #[command(visible_alias = "list")]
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
    },
    /// [Kore-only] Legacy daemon TCP tunnel add
    #[command(hide = true)]
    Add {
        listen_port: u16,
        target: String,
        #[arg(long)]
        json: bool,
    },
    /// [Kore-only] Legacy daemon TCP tunnel remove
    #[command(hide = true)]
    Rm {
        id: String,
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
    // 2. URL with scheme (`http://127.0.0.1:8080/hello`, RFC 3986: starts with ASCII alphabetic)
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if !scheme.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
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
    let node = v21.raw_client().default_node.as_deref();
    match action {
        ForwardAction::New {
            local,
            remote,
            session,
        } => cmd_forward_new(v21, &local, &remote, session.as_deref(), node).await,
        ForwardAction::Ls {
            session,
            all,
            json,
            quiet,
            short,
        } => cmd_forward_ls(v21, session.as_deref(), all, json, quiet, short, node).await,
        ForwardAction::Close {
            forwards,
            session,
            orphaned,
            all,
        } => cmd_forward_close(v21, &forwards, session.as_deref(), orphaned, all, node).await,
        ForwardAction::Open {
            target,
            bind,
            port,
            session,
            url_only,
        } => {
            cmd_forward_open(v21, &target, &bind, port, session.as_deref(), url_only, node).await
        }
        ForwardAction::Share {
            target,
            bind,
            port,
            session,
        } => cmd_forward_share(v21, &target, &bind, port, session.as_deref(), node).await,
        ForwardAction::Add {
            listen_port,
            target,
            json,
        } => {
            crate::forward_cmds::cmd_forward_add(v21.raw_client(), listen_port, &target, node, json)
                .await
        }
        ForwardAction::Rm { id } => {
            crate::forward_cmds::cmd_forward_rm(v21.raw_client(), &id, node, false).await
        }
    }
}

fn expand_local_socket_path(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliExitError::usage("socket path must not be empty").into());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let home = std::env::var("HOME")
            .map_err(|_| CliExitError::runtime("cannot expand ~/: HOME is not set"))?;
        return Ok(PathBuf::from(home).join(rest));
    }
    Ok(PathBuf::from(trimmed))
}

fn format_endpoint_display(ep: &ForwardEndpoint) -> String {
    match ep {
        ForwardEndpoint::Tcp { host, port } => format!("{host}:{port}"),
        ForwardEndpoint::Unix(p) => p.clone(),
    }
}

async fn bridge_stream_to_data_ws<R, W>(
    mut rd: R,
    mut wr: W,
    mut ws_sink: WsSink,
    mut ws_stream: WsStream,
) where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut reader_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if ws_sink.send(WsMsg::Binary(buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = ws_sink.send(WsMsg::Close(None)).await;
    });

    loop {
        tokio::select! {
            _ = &mut reader_task => break,
            next = ws_stream.next() => {
                match next {
                    Some(Ok(WsMsg::Binary(bin))) => {
                        if wr.write_all(&bin).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMsg::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }
    let _ = wr.shutdown().await;
    reader_task.abort();
}

async fn mint_data_ticket(
    raw_client: &KoreClient,
    sid: &SessionId,
    bid: &BlockId,
    data_ref_id: &str,
) -> Result<String> {
    let mut ctrl = crate::v21_rpc::WsControlConn::connect(raw_client).await?;
    let _: Value = ctrl
        .request(
            "session.attach",
            &SessionRequest {
                session_id: sid.clone(),
            },
        )
        .await?;
    let resp: Value = ctrl
        .request(
            "data.connect",
            &json!({
                "session_id": sid,
                "block_id": bid,
                "data_ref_id": data_ref_id,
                "subprotocol": "rex.data.bytes.v1",
            }),
        )
        .await?;
    resp["ticket"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| CliExitError::runtime("data.connect did not return a ticket").into())
}

fn spawn_local_tcp_tunnel_proxy(
    listener: TcpListener,
    raw_client: KoreClient,
    sid: SessionId,
    bid: BlockId,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            let client = raw_client.clone();
            let sid = sid.clone();
            let bid = bid.clone();
            tokio::spawn(async move {
                let Ok(ticket) = mint_data_ticket(&client, &sid, &bid, "tunnel:dial").await else {
                    return;
                };
                let Ok((ws_sink, ws_stream)) =
                    connect_data_ws(&client, &ticket, Some("rex.data.bytes.v1")).await
                else {
                    return;
                };
                let (rd, wr) = stream.into_split();
                bridge_stream_to_data_ws(rd, wr, ws_sink, ws_stream).await;
            });
        }
    })
}

#[cfg(unix)]
fn bind_local_unix_socket(raw_path: &str) -> Result<(tokio::net::UnixListener, PathBuf)> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let resolved = expand_local_socket_path(raw_path)?;
    if let Some(parent) = resolved.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CliExitError::runtime(format!("create {}: {e}", parent.display())))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&resolved) {
        if meta.file_type().is_socket() {
            if std::os::unix::net::UnixStream::connect(&resolved).is_ok() {
                return Err(CliExitError::runtime(format!(
                    "socket {} is already in use",
                    resolved.display()
                ))
                .into());
            }
            let _ = std::fs::remove_file(&resolved);
        } else {
            return Err(CliExitError::runtime(format!(
                "path {} already exists and is not a socket",
                resolved.display()
            ))
            .into());
        }
    }
    let listener = tokio::net::UnixListener::bind(&resolved).map_err(|e| {
        CliExitError::runtime(format!("bind local unix socket {}: {e}", resolved.display()))
    })?;
    let _ = std::fs::set_permissions(&resolved, std::fs::Permissions::from_mode(0o600));
    Ok((listener, resolved))
}

#[cfg(unix)]
fn spawn_local_unix_tunnel_proxy(
    listener: tokio::net::UnixListener,
    raw_client: KoreClient,
    sid: SessionId,
    bid: BlockId,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            let client = raw_client.clone();
            let sid = sid.clone();
            let bid = bid.clone();
            tokio::spawn(async move {
                let Ok(ticket) = mint_data_ticket(&client, &sid, &bid, "tunnel:dial").await else {
                    return;
                };
                let Ok((ws_sink, ws_stream)) =
                    connect_data_ws(&client, &ticket, Some("rex.data.bytes.v1")).await
                else {
                    return;
                };
                let (rd, wr) = stream.into_split();
                bridge_stream_to_data_ws(rd, wr, ws_sink, ws_stream).await;
            });
        }
    })
}

fn spawn_remote_accept_loop(
    raw_client: KoreClient,
    sid: SessionId,
    bid: BlockId,
    connect: ForwardEndpoint,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let Ok(ticket) = mint_data_ticket(&raw_client, &sid, &bid, "tunnel:accept").await
            else {
                break;
            };
            let Ok((ws_sink, mut ws_stream)) =
                connect_data_ws(&raw_client, &ticket, Some("rex.data.bytes.v1")).await
            else {
                tokio::time::sleep(Duration::from_millis(150)).await;
                continue;
            };
            let accepted = match ws_stream.next().await {
                Some(Ok(WsMsg::Text(txt))) => serde_json::from_str::<Value>(&txt)
                    .ok()
                    .and_then(|v| v["accepted"].as_bool())
                    .unwrap_or(false),
                _ => false,
            };
            if !accepted {
                // Listener closed or server terminated the tunnel block.
                break;
            }
            let target = connect.clone();
            tokio::spawn(async move {
                match target {
                    ForwardEndpoint::Tcp { host, port } => {
                        if let Ok(stream) = TcpStream::connect((host.as_str(), port)).await {
                            let (rd, wr) = stream.into_split();
                            bridge_stream_to_data_ws(rd, wr, ws_sink, ws_stream).await;
                        } else {
                            let mut s = ws_sink;
                            let _ = s.send(WsMsg::Close(None)).await;
                        }
                    }
                    ForwardEndpoint::Unix(raw_path) => {
                        #[cfg(unix)]
                        {
                            if let Ok(path) = expand_local_socket_path(&raw_path) {
                                if let Ok(stream) = tokio::net::UnixStream::connect(&path).await {
                                    let (rd, wr) = stream.into_split();
                                    bridge_stream_to_data_ws(rd, wr, ws_sink, ws_stream).await;
                                    return;
                                }
                            }
                            let mut s = ws_sink;
                            let _ = s.send(WsMsg::Close(None)).await;
                        }
                        #[cfg(not(unix))]
                        {
                            let _ = raw_path;
                            let mut s = ws_sink;
                            let _ = s.send(WsMsg::Close(None)).await;
                        }
                    }
                }
            });
        }
    })
}

async fn cmd_forward_new(
    v21: &V21Client,
    local_specs: &[String],
    remote_specs: &[String],
    session: Option<&str>,
    _node: Option<&str>,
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
    let sess = v21.resolve_session(session).await?;
    let sid = sess
        .session_id
        .ok_or_else(|| CliExitError::not_found("session target not found"))?;

    let mut created_blocks: Vec<BlockId> = Vec::new();
    let mut proxy_handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut cleanup_local_sockets: Vec<PathBuf> = Vec::new();

    for (_, spec) in &parsed_local {
        let mut opts = json!({
            "direction": "local",
            "connect": format_endpoint_display(&spec.connect),
        });
        match &spec.connect {
            ForwardEndpoint::Tcp { host, port } => {
                opts["connect_host"] = json!(host);
                opts["connect_port"] = json!(port);
            }
            ForwardEndpoint::Unix(path) => {
                opts["connect_unix"] = json!(path);
            }
        }

        // Bind locally first so bind failures fail cleanly before creating server blocks.
        match &spec.listen {
            ForwardEndpoint::Tcp { host, port } => {
                let bind_addr = format!("{host}:{port}");
                let listener = TcpListener::bind(&bind_addr).await.map_err(|e| {
                    CliExitError::runtime(format!("bind local forward {bind_addr}: {e}"))
                })?;
                let actual_listen = listener.local_addr()?.to_string();
                opts["listen"] = json!(actual_listen);
                let resp: NewBlockResponse = v21
                    .call(
                        "session.new_block",
                        &NewBlockRequest {
                            session_id: sid.clone(),
                            flavor: TUNNEL_DIAL_FLAVOR.to_string(),
                            label: Some(format!("L:{actual_listen}")),
                            options: Some(opts),
                            panel_config: None,
                            host: None,
                            idempotency_key: None,
                        },
                    )
                    .await?;
                let bid = resp.block_id;
                proxy_handles.push(spawn_local_tcp_tunnel_proxy(
                    listener,
                    v21.raw_client().clone(),
                    sid.clone(),
                    bid.clone(),
                ));
                created_blocks.push(bid);
            }
            ForwardEndpoint::Unix(raw_path) => {
                #[cfg(not(unix))]
                {
                    let _ = raw_path;
                    return Err(CliExitError::runtime(
                        "Unix sockets are not supported on this platform",
                    )
                    .into());
                }
                #[cfg(unix)]
                {
                    let (listener, resolved_sock) = bind_local_unix_socket(raw_path)?;
                    let listen_disp = resolved_sock.display().to_string();
                    opts["listen"] = json!(listen_disp);
                    let resp: NewBlockResponse = v21
                        .call(
                            "session.new_block",
                            &NewBlockRequest {
                                session_id: sid.clone(),
                                flavor: TUNNEL_DIAL_FLAVOR.to_string(),
                                label: Some(format!("L:{listen_disp}")),
                                options: Some(opts),
                                panel_config: None,
                                host: None,
                                idempotency_key: None,
                            },
                        )
                        .await?;
                    let bid = resp.block_id;
                    cleanup_local_sockets.push(resolved_sock);
                    proxy_handles.push(spawn_local_unix_tunnel_proxy(
                        listener,
                        v21.raw_client().clone(),
                        sid.clone(),
                        bid.clone(),
                    ));
                    created_blocks.push(bid);
                }
            }
        }
    }

    for (_, spec) in &parsed_remote {
        let mut opts = json!({
            "direction": "remote",
            "connect": format_endpoint_display(&spec.connect),
        });
        match &spec.listen {
            ForwardEndpoint::Tcp { host, port } => {
                opts["listen_host"] = json!(host);
                opts["listen_port"] = json!(port);
                opts["listen"] = json!(format!("{host}:{port}"));
            }
            ForwardEndpoint::Unix(path) => {
                opts["listen_unix"] = json!(path);
                opts["listen"] = json!(path);
            }
        }
        let label = format!("R:{}", format_endpoint_display(&spec.listen));
        let resp: NewBlockResponse = v21
            .call(
                "session.new_block",
                &NewBlockRequest {
                    session_id: sid.clone(),
                    flavor: TUNNEL_LISTEN_FLAVOR.to_string(),
                    label: Some(label),
                    options: Some(opts),
                    panel_config: None,
                    host: None,
                    idempotency_key: None,
                },
            )
            .await?;
        let bid = resp.block_id;
        proxy_handles.push(spawn_remote_accept_loop(
            v21.raw_client().clone(),
            sid.clone(),
            bid.clone(),
            spec.connect.clone(),
        ));
        created_blocks.push(bid);
    }

    // Run in foreground until Ctrl-C/SIGTERM or until all tunnel blocks are closed via `forward close`.
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let mut sigint =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();

    loop {
        let int_fut = async {
            if let Some(ref mut s) = sigint {
                s.recv().await;
            } else {
                std::future::pending::<()>().await;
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
            _ = int_fut => break,
            _ = term_fut => break,
            _ = poll.tick(), if !created_blocks.is_empty() => {
                match v21
                    .call::<SessionRequest, ListBlocksResponse>(
                        "session.list_blocks",
                        &SessionRequest { session_id: sid.clone() },
                    )
                    .await
                {
                    Ok(list) => {
                        let live: std::collections::HashSet<&str> = list
                            .blocks
                            .iter()
                            .map(|b| b.block_id.as_str())
                            .collect();
                        if created_blocks.iter().all(|id| !live.contains(id.as_str())) {
                            break;
                        }
                    }
                    Err(err) => {
                        for h in proxy_handles {
                            h.abort();
                        }
                        for sock in cleanup_local_sockets {
                            let _ = std::fs::remove_file(sock);
                        }
                        if crate::exit::classify_error(&err) == crate::exit::EXIT_NOT_FOUND {
                            return Err(CliExitError::not_found("session was destroyed").into());
                        }
                        return Err(err);
                    }
                }
            }
        }
    }

    for h in proxy_handles {
        h.abort();
    }
    for sock in cleanup_local_sockets {
        let _ = std::fs::remove_file(sock);
    }
    for bid in &created_blocks {
        let _ = v21
            .call::<BlockCloseRequest, Value>(
                "block.close",
                &BlockCloseRequest {
                    session_id: sid.clone(),
                    block_id: Some(bid.clone()),
                    window_id: None,
                    keep_last: None,
                    undoable: Some(false),
                },
            )
            .await;
    }
    Ok(())
}

async fn collect_tunnel_forwards(
    v21: &V21Client,
    session: Option<&str>,
    _all_sessions: bool,
    node: Option<&str>,
) -> Result<Vec<(String, String, String, String, String, String, u64, bool)>> {
    // Returns tuples: (session_id, block_id, state, direction, listen, connect, conns, is_legacy)
    let mut out = Vec::new();
    let sids: Vec<SessionId> = if let Some(sq) = session {
        let st = v21.resolve_session(Some(sq)).await?;
        st.session_id.into_iter().collect()
    } else {
        // Propagate daemon / auth / connectivity errors rather than returning empty list!
        let list: SessionListResponse = v21.call("session.list", &Empty {}).await?;
        list.sessions.into_iter().map(|s| s.session_id).collect()
    };

    for sid in sids {
        let list: ListBlocksResponse = v21
            .call(
                "session.list_blocks",
                &SessionRequest {
                    session_id: sid.clone(),
                },
            )
            .await?;
        for b in list.blocks {
            if b.creator_name != TUNNEL_CREATOR {
                continue;
            }
            let info = v21
                .call_raw(
                    "block.method",
                    Some(&serde_json::to_value(&BlockMethodRequest {
                        session_id: sid.clone(),
                        block_id: b.block_id.clone(),
                        method: "info".into(),
                        args: None,
                        client_seq: None,
                    })?),
                    CliCommand::BlockCall,
                )
                .await
                .unwrap_or_else(|_| json!({}));
            let direction = info["direction"]
                .as_str()
                .unwrap_or(if b.flavor == TUNNEL_LISTEN_FLAVOR {
                    "remote"
                } else {
                    "local"
                })
                .to_string();
            let listen = info["listen"].as_str().unwrap_or("-").to_string();
            let connect = info["connect"].as_str().unwrap_or("-").to_string();
            let conns = info["connections"].as_u64().unwrap_or(0);
            let active = info["active"].as_bool().unwrap_or(true);
            let state = if active { "active" } else { "orphaned" }.to_string();
            out.push((
                sid.0.clone(),
                b.block_id.0,
                state,
                direction,
                listen,
                connect,
                conns,
                false,
            ));
        }
    }

    // Also include legacy daemon TCP tunnels (if any were created via `forward add` / `share`).
    if let Ok(resp) = v21.raw_client().tunnels_list(node).await {
        if let Some(tunnels) = resp["tunnels"].as_array() {
            for t in tunnels {
                let id = t["id"].as_str().unwrap_or("").to_string();
                let lp = t["listen_port"].as_u64().unwrap_or(0);
                let th = t["target_host"].as_str().unwrap_or("127.0.0.1");
                let tp = t["target_port"].as_u64().unwrap_or(0);
                let active = t["active"].as_bool().unwrap_or(true);
                let state = if active { "active" } else { "orphaned" }.to_string();
                let conns = t["connections"].as_u64().unwrap_or(0);
                out.push((
                    String::new(),
                    id,
                    state,
                    "local".into(),
                    format!("127.0.0.1:{lp}"),
                    format!("{th}:{tp}"),
                    conns,
                    true,
                ));
            }
        }
    }
    Ok(out)
}

async fn cmd_forward_ls(
    v21: &V21Client,
    session: Option<&str>,
    all: bool,
    json_out: bool,
    quiet: bool,
    short: bool,
    node: Option<&str>,
) -> Result<()> {
    let entries = collect_tunnel_forwards(v21, session, all, node).await?;

    let mut forwards_json: Vec<Value> = Vec::with_capacity(entries.len());
    let mut rows: Vec<Vec<String>> = Vec::with_capacity(entries.len());
    let mut ids: Vec<String> = Vec::with_capacity(entries.len());

    for (sess_id, id, state, direction, listen, connect, conns, _is_legacy) in entries {
        let dir_label = if direction == "remote" {
            "server -> client"
        } else {
            "client -> server"
        };
        ids.push(id.clone());
        forwards_json.push(json!({
            "session_id": sess_id,
            "block_id": id,
            "state": state,
            "direction": direction,
            "client": "",
            "client_label": "-",
            "listen": listen,
            "connect": connect,
            "connections": conns,
        }));
        rows.push(vec![
            state,
            format_id(&id, short),
            dir_label.into(),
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
        kore_proto::object_model::check_explicit_cli_target(f).map_err(CliExitError::usage)?;
    }
    let entries = collect_tunnel_forwards(v21, session, session.is_none(), node).await?;

    let mut to_close: Vec<(String, String, bool)> = Vec::new();
    if all {
        for (sid, id, _, _, _, _, _, is_legacy) in &entries {
            to_close.push((sid.clone(), id.clone(), *is_legacy));
        }
    } else if orphaned {
        for (sid, id, state, _, _, _, _, is_legacy) in &entries {
            if state != "active" {
                to_close.push((sid.clone(), id.clone(), *is_legacy));
            }
        }
    } else {
        // Resolve every forward ID before closing any (Rex exit 3 on unknown forward).
        // Require either an exact full ID match or a suffix of at least 4 characters.
        for q in forwards {
            let q_low = q.to_ascii_lowercase();
            let matches: Vec<&(String, String, String, String, String, String, u64, bool)> =
                entries
                    .iter()
                    .filter(|(_, id, _, _, _, _, _, _)| {
                        id == q || (q_low.len() >= 4 && id.to_ascii_lowercase().ends_with(&q_low))
                    })
                    .collect();
            match matches.as_slice() {
                [] => {
                    return Err(CliExitError::not_found(format!(
                        "block target {q:?} not found"
                    ))
                    .into());
                }
                [one] => to_close.push((one.0.clone(), one.1.clone(), one.7)),
                _ => {
                    return Err(CliExitError::not_found(format!(
                        "block target {q:?} is ambiguous"
                    ))
                    .into());
                }
            }
        }
    }

    for (sid, id, is_legacy) in to_close {
        if is_legacy {
            let _ = v21.raw_client().tunnels_rm(&id, node).await?;
        } else {
            let _ = v21
                .call::<BlockCloseRequest, Value>(
                    "block.close",
                    &BlockCloseRequest {
                        session_id: SessionId::new(sid),
                        block_id: Some(BlockId::new(id)),
                        window_id: None,
                        keep_last: None,
                        undoable: Some(false),
                    },
                )
                .await?;
        }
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
    node: Option<&str>,
) -> Result<()> {
    let Some(parsed) = parse_open_or_share_target(target) else {
        // Resolve as terminal block (Rex: unknown block -> exit 3).
        let _bt = v21.resolve_block_opt_explicit(session, None, Some(target)).await?;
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
    let actual_listen = listener.local_addr()?.to_string();
    let rewritten = format_rewritten_url(&parsed, &bind_host, bound_port, false);

    // Arm interrupt handlers BEFORE printing the URL so callers signalling immediately
    // after reading stdout never race against signal registration.
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    let raw = v21.raw_client();
    let is_remote = node.is_some()
        || (!raw.base_url.starts_with("unix://")
            && !raw.base_url.starts_with("http://127.0.0.1:")
            && !raw.base_url.starts_with("http://localhost:"));

    let mut tunnel_cleanup: Option<(SessionId, BlockId)> = None;
    let handle = if is_remote {
        let sess = v21.resolve_session(session).await?;
        let sid = sess
            .session_id
            .ok_or_else(|| CliExitError::not_found("session target not found"))?;
        let opts = json!({
            "direction": "local",
            "listen": actual_listen,
            "connect": format!("{}:{}", parsed.target_host, parsed.target_port),
            "connect_host": parsed.target_host,
            "connect_port": parsed.target_port,
        });
        let resp: NewBlockResponse = v21
            .call(
                "session.new_block",
                &NewBlockRequest {
                    session_id: sid.clone(),
                    flavor: TUNNEL_DIAL_FLAVOR.to_string(),
                    label: Some(format!("L:{actual_listen}")),
                    options: Some(opts),
                    panel_config: None,
                    host: None,
                    idempotency_key: None,
                },
            )
            .await?;
        let bid = resp.block_id;
        tunnel_cleanup = Some((sid.clone(), bid.clone()));
        spawn_local_tcp_tunnel_proxy(listener, raw.clone(), sid, bid)
    } else {
        spawn_tcp_proxy(
            listener,
            format!("{}:{}", parsed.target_host, parsed.target_port),
        )
    };

    println!("{rewritten}");
    let _ = io::stdout().flush();

    if !url_only {
        launch_browser(&rewritten);
    }

    wait_for_armed_interrupt(&mut sigint, &mut sigterm).await;
    handle.abort();
    if let Some((sid, bid)) = tunnel_cleanup {
        let _ = v21
            .call::<BlockCloseRequest, Value>(
                "block.close",
                &BlockCloseRequest {
                    session_id: sid,
                    block_id: Some(bid),
                    window_id: None,
                    keep_last: None,
                    undoable: Some(false),
                },
            )
            .await;
    }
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
    // Universal Invariant I7: NEVER pass URLs into `/bin/sh -c` (prevents shell
    // command injection via query/fragment characters). Spawn browser directly via argv.
    if url.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return;
    }
    if let Ok(browser_env) = std::env::var("BROWSER") {
        for entry in browser_env.split(':').map(str::trim).filter(|s| !s.is_empty()) {
            let mut parts = entry.split_whitespace();
            let Some(prog) = parts.next() else { continue };
            let mut args: Vec<String> = Vec::new();
            let mut substituted = false;
            for tok in parts {
                if tok.contains("%s") {
                    args.push(tok.replace("%s", url));
                    substituted = true;
                } else {
                    args.push(tok.to_string());
                }
            }
            if !substituted {
                args.push(url.to_string());
            }
            if std::process::Command::new(prog)
                .args(&args)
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
