//! Legacy `[Kore-only]` daemon TCP tunnel helpers (`kore forward add` / `kore forward rm`).

use anyhow::Result;

use crate::client::KoreClient;
use crate::exit::CliExitError;

fn parse_host_port(spec: &str) -> Result<(String, u16)> {
    let trimmed = spec.trim();
    let Some((host, port_str)) = trimmed.rsplit_once(':') else {
        return Err(
            CliExitError::usage(format!("invalid target '{spec}'; expected HOST:PORT")).into(),
        );
    };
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
