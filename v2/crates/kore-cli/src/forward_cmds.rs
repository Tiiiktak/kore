//! Rex-parity `kore forward` (`fwd`) command handlers (`ls`, `new`, `open`, `share`,
//! `ssh-agent`, `close`, plus `[Kore-only] add`/`rm`).

use anyhow::Result;
use serde_json::{json, Value};

use crate::client::{HttpStatusError, KoreClient};
use crate::exit::{go_quote, CliExitError};

/// Parsed endpoint inside a `forward new` `-L`/`-R` spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardEndpoint {
    Tcp { host: String, port: u16 },
    UnixSocket(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardSpec {
    pub listen: ForwardEndpoint,
    pub connect: ForwardEndpoint,
}

fn bad_forward_spec(raw: &str) -> anyhow::Error {
    CliExitError::usage(format!(
        "forward {}: want [bind_address:]port:host:hostport, [bind_address:]port:socket, socket:host:hostport or socket:socket",
        go_quote(raw)
    ))
    .into()
}

fn is_socket_token(s: &str) -> bool {
    s.contains('/')
}

fn parse_port(s: &str) -> Option<u16> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u16>().ok()
}

/// Split a spec on `:` while preserving bracketed IPv6 literals like `[::1]`.
fn split_spec_colons(raw: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let bytes = raw.as_bytes();
    let mut in_bracket = false;
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'[' => in_bracket = true,
            b']' => {
                if !in_bracket {
                    return None;
                }
                in_bracket = false;
            }
            b':' if !in_bracket => {
                parts.push(&raw[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if in_bracket {
        return None;
    }
    parts.push(&raw[start..]);
    Some(parts)
}

fn clean_host(h: &str) -> String {
    h.trim_start_matches('[').trim_end_matches(']').to_string()
}

/// Parse a Rex `forward new` spec:
/// - `[bind_address:]port:host:hostport`
/// - `[bind_address:]port:socket`
/// - `socket:host:hostport`
/// - `socket:socket`
pub fn parse_forward_spec(raw: &str) -> Result<ForwardSpec> {
    let parts = split_spec_colons(raw).ok_or_else(|| bad_forward_spec(raw))?;
    if parts.iter().any(|p| p.is_empty()) {
        return Err(bad_forward_spec(raw));
    }
    match parts.as_slice() {
        // socket:socket OR port:socket
        [a, b] => {
            if !is_socket_token(b) {
                return Err(bad_forward_spec(raw));
            }
            let listen = if is_socket_token(a) {
                ForwardEndpoint::UnixSocket((*a).to_string())
            } else if let Some(p) = parse_port(a) {
                ForwardEndpoint::Tcp {
                    host: "127.0.0.1".into(),
                    port: p,
                }
            } else {
                return Err(bad_forward_spec(raw));
            };
            Ok(ForwardSpec {
                listen,
                connect: ForwardEndpoint::UnixSocket((*b).to_string()),
            })
        }
        // bind:port:socket OR socket:host:hostport OR port:host:hostport
        [a, b, c] => {
            if is_socket_token(c) {
                let Some(port) = parse_port(b) else {
                    return Err(bad_forward_spec(raw));
                };
                if is_socket_token(a) {
                    return Err(bad_forward_spec(raw));
                }
                Ok(ForwardSpec {
                    listen: ForwardEndpoint::Tcp {
                        host: clean_host(a),
                        port,
                    },
                    connect: ForwardEndpoint::UnixSocket((*c).to_string()),
                })
            } else {
                let Some(hostport) = parse_port(c) else {
                    return Err(bad_forward_spec(raw));
                };
                if is_socket_token(b) {
                    return Err(bad_forward_spec(raw));
                }
                let listen = if is_socket_token(a) {
                    ForwardEndpoint::UnixSocket((*a).to_string())
                } else if let Some(port) = parse_port(a) {
                    ForwardEndpoint::Tcp {
                        host: "127.0.0.1".into(),
                        port,
                    }
                } else {
                    return Err(bad_forward_spec(raw));
                };
                Ok(ForwardSpec {
                    listen,
                    connect: ForwardEndpoint::Tcp {
                        host: clean_host(b),
                        port: hostport,
                    },
                })
            }
        }
        // bind:port:host:hostport
        [bind, port_s, host, hostport_s] => {
            if is_socket_token(bind) || is_socket_token(host) {
                return Err(bad_forward_spec(raw));
            }
            let (Some(port), Some(hostport)) = (parse_port(port_s), parse_port(hostport_s)) else {
                return Err(bad_forward_spec(raw));
            };
            Ok(ForwardSpec {
                listen: ForwardEndpoint::Tcp {
                    host: clean_host(bind),
                    port,
                },
                connect: ForwardEndpoint::Tcp {
                    host: clean_host(host),
                    port: hostport,
                },
            })
        }
        _ => Err(bad_forward_spec(raw)),
    }
}

pub fn short_id(full_id: &str) -> String {
    let hex: String = full_id.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() >= 6 {
        hex[hex.len() - 6..].to_string()
    } else {
        full_id.to_string()
    }
}

fn tunnel_to_rex_forward(t: &Value) -> Value {
    let id = t["id"].as_str().unwrap_or("");
    let lp = t["listen_port"].as_u64().unwrap_or(0);
    let th = t["target_host"].as_str().unwrap_or("127.0.0.1");
    let tp = t["target_port"].as_u64().unwrap_or(0);
    let active = t["active"].as_bool().unwrap_or(true);
    let state = if active { "active" } else { "orphaned" };
    let direction = t["direction"].as_str().unwrap_or("local");
    let session_id = t["session_id"].as_str().unwrap_or("");
    let client = t["client"].as_str().unwrap_or("");
    let client_label = t["client_label"].as_str().unwrap_or("-");
    let conns = t["connections"].as_u64().unwrap_or(0);
    json!({
        "session_id": session_id,
        "block_id": id,
        "state": state,
        "direction": direction,
        "client": client,
        "client_label": client_label,
        "listen": format!("127.0.0.1:{lp}"),
        "connect": format!("{th}:{tp}"),
        "connections": conns,
    })
}

/// Format Rex-parity `forward ls` human table (always prints header even when empty).
pub fn format_forward_ls_human(forwards: &[Value], show_session: bool, short: bool) -> String {
    if forwards.is_empty() {
        return if show_session {
            "SESSION  STATE  ID  DIRECTION  CLIENT  LISTEN  CONNECT  CONNS".to_string()
        } else {
            "STATE  ID  DIRECTION  CLIENT  LISTEN  CONNECT  CONNS".to_string()
        };
    }

    let rows: Vec<Vec<String>> = forwards
        .iter()
        .map(|f| {
            let full_id = f["block_id"].as_str().unwrap_or("-");
            let id_col = if short {
                short_id(full_id)
            } else {
                full_id.to_string()
            };
            let dir_col = match f["direction"].as_str().unwrap_or("local") {
                "remote" => "server -> client",
                _ => "client -> server",
            };
            let sess = f["session_id"].as_str().filter(|s| !s.is_empty()).unwrap_or("-");
            let state = f["state"].as_str().unwrap_or("active");
            let client = f["client_label"].as_str().filter(|s| !s.is_empty()).unwrap_or("-");
            let listen = f["listen"].as_str().unwrap_or("-");
            let connect = f["connect"].as_str().unwrap_or("-");
            let conns = f["connections"].as_u64().unwrap_or(0).to_string();
            if show_session {
                vec![
                    sess.to_string(),
                    state.to_string(),
                    id_col,
                    dir_col.to_string(),
                    client.to_string(),
                    listen.to_string(),
                    connect.to_string(),
                    conns,
                ]
            } else {
                vec![
                    state.to_string(),
                    id_col,
                    dir_col.to_string(),
                    client.to_string(),
                    listen.to_string(),
                    connect.to_string(),
                    conns,
                ]
            }
        })
        .collect();

    let headers: &[&str] = if show_session {
        &["SESSION", "STATE", "ID", "DIRECTION", "CLIENT", "LISTEN", "CONNECT", "CONNS"]
    } else {
        &["STATE", "ID", "DIRECTION", "CLIENT", "LISTEN", "CONNECT", "CONNS"]
    };
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for r in &rows {
        for (i, cell) in r.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }

    let format_row = |cols: &[&str]| -> String {
        let last = cols.len() - 1;
        cols.iter()
            .enumerate()
            .map(|(i, c)| {
                if i == last {
                    (*c).to_string()
                } else {
                    format!("{:<width$}", c, width = widths[i])
                }
            })
            .collect::<Vec<_>>()
            .join("  ")
    };

    let mut lines = vec![format_row(headers)];
    for r in &rows {
        let refs: Vec<&str> = r.iter().map(String::as_str).collect();
        lines.push(format_row(&refs));
    }
    lines.join("\n")
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_forward_ls(
    client: &KoreClient,
    session: Option<&str>,
    all: bool,
    quiet: bool,
    short: bool,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }
    let resp = client.tunnels_list(node).await?;
    let tunnels = resp["tunnels"].as_array().cloned().unwrap_or_default();
    let forwards: Vec<Value> = tunnels.iter().map(tunnel_to_rex_forward).collect();

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "forwards": forwards }))?
        );
        return Ok(());
    }
    if quiet {
        for f in &forwards {
            if let Some(id) = f["block_id"].as_str() {
                println!("{id}");
            }
        }
        return Ok(());
    }
    println!("{}", format_forward_ls_human(&forwards, all, short));
    Ok(())
}

pub async fn cmd_forward_new(
    client: &KoreClient,
    locals: &[String],
    remotes: &[String],
    session: Option<&str>,
    node: Option<&str>,
) -> Result<()> {
    if locals.is_empty() && remotes.is_empty() {
        return Err(CliExitError::usage("give at least one -L or -R forward spec").into());
    }
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }
    let mut parsed_locals = Vec::with_capacity(locals.len());
    for raw in locals {
        parsed_locals.push(parse_forward_spec(raw)?);
    }
    let mut parsed_remotes = Vec::with_capacity(remotes.len());
    for raw in remotes {
        parsed_remotes.push(parse_forward_spec(raw)?);
    }
    if !parsed_remotes.is_empty() {
        return Err(CliExitError::runtime(
            "reverse (-R) client-relayed forwards require v2.1 tunnel blocks (not yet enabled on this server)",
        )
        .into());
    }

    let mut created_ids = Vec::new();
    for spec in &parsed_locals {
        match (&spec.listen, &spec.connect) {
            (
                ForwardEndpoint::Tcp { port: lp, .. },
                ForwardEndpoint::Tcp {
                    host: th,
                    port: tp,
                },
            ) => {
                let resp = client.tunnels_add(*lp, th, *tp, node).await?;
                if let Some(id) = resp["tunnel"]["id"]
                    .as_str()
                    .or_else(|| resp["id"].as_str())
                {
                    created_ids.push(id.to_string());
                }
            }
            _ => {
                for id in &created_ids {
                    let _ = client.tunnels_rm(id, node).await;
                }
                return Err(CliExitError::runtime(
                    "Unix socket forwards require v2.1 tunnel blocks (not yet enabled on this server)",
                )
                .into());
            }
        }
    }

    // Run in foreground until Ctrl-C, then close created tunnels cleanly.
    let _ = tokio::signal::ctrl_c().await;
    for id in &created_ids {
        let _ = client.tunnels_rm(id, node).await;
    }
    Ok(())
}

pub async fn cmd_forward_open(
    _client: &KoreClient,
    target: &str,
    _bind: &str,
    _port: Option<u16>,
    session: Option<&str>,
    _url_only: bool,
) -> Result<()> {
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }
    if target.trim().is_empty() {
        return Err(CliExitError::usage("forward target must not be empty").into());
    }
    Err(CliExitError::runtime(
        "command \"kore forward open\" requires v2.1 tunnel blocks (not yet enabled on this server)",
    )
    .into())
}

pub async fn cmd_forward_share(
    _client: &KoreClient,
    target: &str,
    _bind: &str,
    _port: Option<u16>,
    session: Option<&str>,
) -> Result<()> {
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }
    if target.trim().is_empty() {
        return Err(CliExitError::usage("forward target must not be empty").into());
    }
    Err(CliExitError::runtime(
        "command \"kore forward share\" requires v2.1 tunnel blocks (not yet enabled on this server)",
    )
    .into())
}

pub async fn cmd_forward_ssh_agent(
    _client: &KoreClient,
    agent: Option<&str>,
    session: Option<&str>,
) -> Result<()> {
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }
    let sock = agent
        .map(String::from)
        .or_else(|| std::env::var("SSH_AUTH_SOCK").ok())
        .filter(|s| !s.trim().is_empty());
    if sock.is_none() {
        return Err(CliExitError::runtime("SSH_AUTH_SOCK is not set and --agent was not given").into());
    }
    Err(CliExitError::runtime(
        "command \"kore forward ssh-agent\" requires v2.1 tunnel blocks (not yet enabled on this server)",
    )
    .into())
}

pub async fn cmd_forward_close(
    client: &KoreClient,
    ids: &[String],
    session: Option<&str>,
    orphaned: bool,
    all: bool,
    node: Option<&str>,
) -> Result<()> {
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }
    for id in ids {
        crate::exit::validate_target(id)?;
    }
    if ids.is_empty() && !orphaned && !all {
        return Err(
            CliExitError::usage("give at least one forward ID, or pass --orphaned or --all").into(),
        );
    }

    if all || orphaned {
        let resp = client.tunnels_list(node).await?;
        let tunnels = resp["tunnels"].as_array().cloned().unwrap_or_default();
        for t in tunnels {
            let active = t["active"].as_bool().unwrap_or(true);
            if orphaned && active {
                continue;
            }
            if let Some(id) = t["id"].as_str() {
                let _ = client.tunnels_rm(id, node).await;
            }
        }
        return Ok(());
    }

    for id in ids {
        if let Err(err) = client.tunnels_rm(id, node).await {
            if let Some(he) = err.downcast_ref::<HttpStatusError>() {
                if he.status == 404 {
                    return Err(CliExitError::not_found(format!(
                        "block target {} not found",
                        go_quote(id)
                    ))
                    .into());
                }
            }
            return Err(err);
        }
    }
    Ok(())
}

pub fn parse_host_port(spec: &str) -> Result<(String, u16)> {
    let (host, port_str) = spec
        .rsplit_once(':')
        .ok_or_else(|| CliExitError::usage(format!("expected <target_host:port>, got '{spec}'")))?;
    let clean_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean_host.is_empty() {
        return Err(CliExitError::usage(format!("empty target host in '{spec}'")).into());
    }
    let port: u16 = port_str
        .trim()
        .parse()
        .map_err(|_| CliExitError::usage(format!("invalid target port in '{spec}'")))?;
    Ok((clean_host.to_string(), port))
}

pub async fn cmd_forward_add(
    client: &KoreClient,
    listen_port: u16,
    target_spec: &str,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let (host, port) = parse_host_port(target_spec)?;
    let resp = client.tunnels_add(listen_port, &host, port, node).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        let id = resp["tunnel"]["id"]
            .as_str()
            .or_else(|| resp["id"].as_str())
            .unwrap_or("ok");
        println!("tunnel {id}: 127.0.0.1:{listen_port} -> {host}:{port}");
    }
    Ok(())
}

pub async fn cmd_forward_rm(
    client: &KoreClient,
    id: &str,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let resp = client.tunnels_rm(id, node).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("removed tunnel {id}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exit::{classify_error, EXIT_USAGE};

    #[test]
    fn parse_forward_spec_matches_rex_grammar_and_error() {
        assert_eq!(
            parse_forward_spec("8080:127.0.0.1:80").unwrap(),
            ForwardSpec {
                listen: ForwardEndpoint::Tcp { host: "127.0.0.1".into(), port: 8080 },
                connect: ForwardEndpoint::Tcp { host: "127.0.0.1".into(), port: 80 },
            }
        );
        assert_eq!(
            parse_forward_spec("*:8080:localhost:3000").unwrap(),
            ForwardSpec {
                listen: ForwardEndpoint::Tcp { host: "*".into(), port: 8080 },
                connect: ForwardEndpoint::Tcp { host: "localhost".into(), port: 3000 },
            }
        );
        assert_eq!(
            parse_forward_spec("/tmp/a.sock:/tmp/b.sock").unwrap(),
            ForwardSpec {
                listen: ForwardEndpoint::UnixSocket("/tmp/a.sock".into()),
                connect: ForwardEndpoint::UnixSocket("/tmp/b.sock".into()),
            }
        );
        assert_eq!(
            parse_forward_spec("8080:/var/run/app.sock").unwrap(),
            ForwardSpec {
                listen: ForwardEndpoint::Tcp { host: "127.0.0.1".into(), port: 8080 },
                connect: ForwardEndpoint::UnixSocket("/var/run/app.sock".into()),
            }
        );

        let err = parse_forward_spec("not-a-spec").unwrap_err();
        assert_eq!(classify_error(&err), EXIT_USAGE);
        assert_eq!(
            err.to_string(),
            r#"forward "not-a-spec": want [bind_address:]port:host:hostport, [bind_address:]port:socket, socket:host:hostport or socket:socket"#
        );
    }

    #[test]
    fn forward_ls_empty_and_table_match_rex_golden() {
        assert_eq!(
            format_forward_ls_human(&[], false, true),
            "STATE  ID  DIRECTION  CLIENT  LISTEN  CONNECT  CONNS"
        );
        assert_eq!(
            format_forward_ls_human(&[], true, true),
            "SESSION  STATE  ID  DIRECTION  CLIENT  LISTEN  CONNECT  CONNS"
        );

        let sample = vec![json!({
            "session_id": "session:01a28f05-d771-7c58-b922-8dae48e8c4e8",
            "block_id": "block:01a28f05-d771-7c58-b922-8dae48e8c4e8",
            "state": "active",
            "direction": "local",
            "client": "client:01",
            "client_label": "devbox",
            "listen": "127.0.0.1:8080",
            "connect": "127.0.0.1:3000",
            "connections": 0,
        })];
        let table = format_forward_ls_human(&sample, false, true);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("STATE"));
        assert!(lines[1].contains("e8c4e8"));
        assert!(lines[1].contains("client -> server"));
    }

    #[test]
    fn parse_host_port_ipv4_and_ipv6() {
        assert_eq!(parse_host_port("127.0.0.1:8080").unwrap(), ("127.0.0.1".into(), 8080));
        assert_eq!(parse_host_port("[::1]:3000").unwrap(), ("::1".into(), 3000));
        assert_eq!(
            classify_error(&parse_host_port("missing_port").unwrap_err()),
            EXIT_USAGE
        );
    }
}
