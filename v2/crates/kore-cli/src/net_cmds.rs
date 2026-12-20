//! File transfer (`cp`), TCP port forwarding (`forward`/`fwd`), browser broadcast (`open`),
//! host management (`hosts`), `whoami`, and raw REST (`api`) command handlers.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::client::KoreClient;
use crate::hosts::{HostEntry, HostEntryPublic, HostsConfig, ResolvedTarget};
use kore_proto::endpoint::{normalize_tls_fingerprint, KoreEndpointSpec};
use kore_proto::pairing::{KorePairingUri, PairClaimRequest, PairClaimResponse};

const READ_CHUNK_SIZE: usize = 65_536;
const UPLOAD_CHUNK_SIZE: usize = 262_144;

pub async fn cmd_cp(
    client: &KoreClient,
    src: &str,
    dst: &str,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let src_remote = src.starts_with(':');
    let dst_remote = dst.starts_with(':');
    if src_remote == dst_remote {
        return Err(crate::exit::CliExitError::usage(
            "exactly one of <src> or <dst> must start with ':' (e.g. `kore cp :remote/f local/f` or `kore cp local/f :remote/f`)"
        ).into());
    }

    if src_remote {
        let remote = &src[1..];
        let mut local_path = PathBuf::from(dst);
        if local_path.is_dir() {
            let fname = Path::new(remote)
                .file_name()
                .ok_or_else(|| anyhow!("cannot infer filename from remote path '{remote}'"))?;
            local_path = local_path.join(fname);
        }
        let mut file = File::create(&local_path)
            .with_context(|| format!("create local file {}", local_path.display()))?;
        let mut offset: u64 = 0;
        loop {
            let resp = match client.fs_readb(remote, offset, READ_CHUNK_SIZE, node).await {
                Ok(v) => v,
                Err(err) => {
                    // Method-level remote file not-found exits 1 (not target-resolution exit 3).
                    if let Some(he) = err.downcast_ref::<crate::client::HttpStatusError>() {
                        if he.status == 404 {
                            return Err(crate::exit::CliExitError::runtime(format!(
                                "not found: {remote}"
                            ))
                            .into());
                        }
                    }
                    return Err(err);
                }
            };
            let b64 = resp["data"].as_str().unwrap_or("");
            let chunk = B64.decode(b64).context("decode base64 chunk from fs/readb")?;
            if !chunk.is_empty() {
                file.write_all(&chunk)?;
                offset += chunk.len() as u64;
            }
            if resp["eof"].as_bool().unwrap_or(false) || chunk.is_empty() {
                break;
            }
        }
        file.flush()?;
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "direction": "download",
                    "remote": remote,
                    "local": local_path.display().to_string(),
                    "bytes": offset,
                }))?
            );
        } else {
            println!("downloaded {remote} -> {} ({offset} bytes)", local_path.display());
        }
    } else {
        let remote = &dst[1..];
        if Path::new(src).is_dir() {
            return Err(crate::exit::CliExitError::usage(format!(
                "cannot copy directory '{src}' without -r"
            ))
            .into());
        }
        let mut file = File::open(src).with_context(|| format!("open local file {src}"))?;
        let mut buf = vec![0u8; UPLOAD_CHUNK_SIZE];
        let mut offset: u64 = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                if offset == 0 {
                    client.fs_upload(remote, "", 0, false, node).await?;
                }
                break;
            }
            let b64 = B64.encode(&buf[..n]);
            client.fs_upload(remote, &b64, offset, offset > 0, node).await?;
            offset += n as u64;
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "direction": "upload",
                    "local": src,
                    "remote": remote,
                    "bytes": offset,
                }))?
            );
        } else {
            println!("uploaded {src} -> {remote} ({offset} bytes)");
        }
    }
    Ok(())
}

pub fn parse_host_port(spec: &str) -> Result<(String, u16)> {
    let (host, port_str) = spec
        .rsplit_once(':')
        .ok_or_else(|| crate::exit::CliExitError::usage(format!("expected <target_host:port>, got '{spec}'")))?;
    let clean_host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if clean_host.is_empty() {
        return Err(crate::exit::CliExitError::usage(format!("empty target host in '{spec}'")).into());
    }
    let port: u16 = port_str
        .trim()
        .parse()
        .map_err(|_| crate::exit::CliExitError::usage(format!("invalid target port in '{spec}'")))?;
    Ok((clean_host.to_string(), port))
}

pub async fn cmd_forward_list(
    client: &KoreClient,
    node: Option<&str>,
    json_out: bool,
) -> Result<()> {
    let resp = client.tunnels_list(node).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }
    let tunnels = resp["tunnels"].as_array().cloned().unwrap_or_default();
    if tunnels.is_empty() {
        println!("(no active tunnels)");
        return Ok(());
    }
    println!("{:<14} {:<8} {:<24} {:<8} TX/RX", "ID", "LISTEN", "TARGET", "ACTIVE");
    for t in tunnels {
        let id = t["id"].as_str().unwrap_or("");
        let lp = t["listen_port"].as_u64().unwrap_or(0);
        let th = t["target_host"].as_str().unwrap_or("");
        let tp = t["target_port"].as_u64().unwrap_or(0);
        let active = t["active"].as_bool().unwrap_or(false);
        let tx = t["bytes_tx"].as_u64().unwrap_or(0);
        let rx = t["bytes_rx"].as_u64().unwrap_or(0);
        println!("{id:<14} {lp:<8} {th}:{tp:<18} {active:<8} {tx}/{rx}");
    }
    Ok(())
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

pub async fn cmd_open(client: &KoreClient, url: &str, json_out: bool) -> Result<()> {
    let resp = client.open_url(url).await?;
    if resp["delivered"].as_u64() == Some(0) {
        return Err(
            crate::exit::CliExitError::not_found("no connected app client available to open URL")
                .into(),
        );
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("broadcast open-url: {url}");
    }
    Ok(())
}

pub async fn cmd_api(
    client: &KoreClient,
    method: &str,
    path: &str,
    data: Option<&str>,
) -> Result<()> {
    let body: Option<Value> = match data {
        Some(raw) => Some(
            serde_json::from_str(raw)
                .map_err(|e| crate::exit::CliExitError::usage(format!("invalid --data JSON: {e}")))?,
        ),
        None => None,
    };
    let resp = client.api(method, path, body.as_ref()).await?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

pub async fn cmd_hosts_list(
    client: &KoreClient,
    cfg: &HostsConfig,
    json_out: bool,
) -> Result<()> {
    let roster = client.roster().await.ok();
    let join = client.join_info().await.ok();
    let relay = client.relay_hosts().await.ok();

    if json_out {
        let redacted: Vec<HostEntryPublic> = cfg.hosts.iter().map(HostEntryPublic::from).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "configured": redacted,
                "roster": roster,
                "join": join,
                "relay": relay,
            }))?
        );
        return Ok(());
    }

    println!("Configured hosts (~/.config/kore/hosts.json):");
    if cfg.hosts.is_empty() {
        println!("  (none)");
    } else {
        for h in &cfg.hosts {
            let star = if h.default { "*" } else { " " };
            let nip = if h.node_ip.is_empty() { "-" } else { &h.node_ip };
            let fp_suffix = h
                .tls_fingerprint
                .as_deref()
                .map(|f| {
                    let short: String = f.chars().take(20).collect();
                    format!(" fp={short}…")
                })
                .unwrap_or_default();
            println!("  {star} {:<16} {:<32} node={nip}{fp_suffix}", h.alias, h.url);
        }
    }

    if let Some(ref r) = roster {
        if let Some(nodes) = r["nodes"].as_array() {
            println!("\nCluster nodes ({}):", client.base_url);
            for n in nodes {
                println!(
                    "  {:<18} label={:<16} online={}",
                    n["ip"].as_str().or_else(|| n["node_ip"].as_str()).unwrap_or(""),
                    n["label"].as_str().unwrap_or(""),
                    n["online"].as_bool().unwrap_or(true),
                );
            }
        }
    }
    if let Some(ref j) = join {
        if let Some(cmd) = j["command"].as_str().filter(|s| !s.is_empty()) {
            println!("\nCluster join command:\n  {cmd}");
        }
    }
    if let Some(ref rel) = relay {
        if let Some(arr) = rel["hosts"].as_array() {
            println!("\nRelay hosts ({}):", client.base_url);
            for h in arr {
                println!(
                    "  {:<20} label={:<16} clients={}",
                    h["host_id"].as_str().unwrap_or(""),
                    h["label"].as_str().unwrap_or(""),
                    h["clients"].as_u64().unwrap_or(0),
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_hosts_add(
    cfg: &mut HostsConfig,
    first: String,
    second: Option<String>,
    alias_override: Option<String>,
    token: Option<String>,
    tls_fp: Option<String>,
    node_ip: Option<String>,
    default: bool,
    timeout: std::time::Duration,
    json_out: bool,
) -> Result<()> {
    // Mode 1: `kore hosts add kore://pair?...` (claims pairing session and stores pinned token).
    if first.trim().starts_with("kore://pair?") || first.trim().starts_with("KORE://pair?") {
        let pairing = KorePairingUri::parse(&first)
            .map_err(|e| crate::exit::CliExitError::usage(format!("invalid pairing URI: {e}")))?;
        let claim_req = PairClaimRequest {
            code: pairing.code.clone(),
            device_name: std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.trim().is_empty()))
                .or_else(|| Some("kore-cli".into())),
            client_kind: Some("cli".into()),
        };

        let mut last_err: Option<anyhow::Error> = None;
        let mut claimed: Option<(String, PairClaimResponse)> = None;
        let effective_fp = tls_fp.as_deref().or(pairing.fp.as_deref());

        for addr in &pairing.addrs {
            let Ok(spec) = KoreEndpointSpec::parse_or_host_port(addr) else {
                continue;
            };
            let KoreEndpointSpec::Http(http_spec) = spec else {
                continue;
            };
            let base = http_spec.base_url();
            let fp_for_addr = effective_fp.or(http_spec.tls_fingerprint.as_deref());
            let client = match KoreClient::with_transport(
                base.clone(),
                String::new(),
                None,
                None,
                fp_for_addr,
                timeout,
                false,
            ) {
                Ok(c) => c,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            let body = serde_json::to_value(&claim_req)?;
            match client.api("POST", "/api/v2/pair/claim", Some(&body)).await {
                Ok(val) => {
                    let resp: PairClaimResponse = serde_json::from_value(val)
                        .context("decode /api/v2/pair/claim response")?;
                    claimed = Some((base, resp));
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }

        let (matched_url, resp) = claimed.ok_or_else(|| {
            last_err.unwrap_or_else(|| {
                crate::exit::CliExitError::unreachable(
                    "no reachable HTTP(S) pairing address succeeded in kore://pair URI",
                )
                .into()
            })
        })?;

        let alias = alias_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(second.as_deref().map(str::trim).filter(|s| !s.is_empty()))
            .or(pairing.name.as_deref())
            .or((!resp.label.trim().is_empty()).then_some(resp.label.as_str()))
            .unwrap_or(&resp.host_id)
            .to_string();

        let final_fp = match resp
            .tls_fingerprint
            .as_deref()
            .or(effective_fp)
        {
            Some(fp) => Some(
                normalize_tls_fingerprint(fp)
                    .map_err(|e| crate::exit::CliExitError::usage(e.to_string()))?,
            ),
            None => None,
        };
        let endpoints = if resp.endpoints.is_empty() {
            pairing.addrs.clone()
        } else {
            resp.endpoints.clone()
        };
        let transport = pairing
            .transport
            .map(|t| t.as_str().to_string())
            .or_else(|| {
                KoreEndpointSpec::parse_or_host_port(&matched_url)
                    .ok()
                    .map(|s| s.transport_kind().as_str().to_string())
            });

        let entry = HostEntry {
            alias: alias.clone(),
            url: matched_url,
            token: resp.token,
            node_ip: node_ip.unwrap_or_default(),
            tls_fingerprint: final_fp,
            endpoints,
            host_id: Some(resp.host_id),
            transport,
            default,
        };
        cfg.add(entry.clone())?;
        cfg.save_default()?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&HostEntryPublic::from(&entry))?);
        } else {
            println!(
                "paired and saved host '{}' ({}, token_id={})",
                alias, entry.url, resp.token_id
            );
        }
        return Ok(());
    }

    // Mode 2: `kore hosts add <ALIAS> <URL>` or `kore hosts add <URL> --alias <ALIAS>`.
    let (alias, raw_url) = match second {
        Some(url) => (alias_override.unwrap_or(first), url),
        None => {
            let spec = KoreEndpointSpec::parse_or_host_port(&first).map_err(|e| {
                crate::exit::CliExitError::usage(format!(
                    "expected `<ALIAS> <ENDPOINT>` or `kore://pair?...`: {e}"
                ))
            })?;
            let derived = alias_override.unwrap_or_else(|| match &spec {
                KoreEndpointSpec::Http(h) => h.host.clone(),
                KoreEndpointSpec::Ssh(s) => s.host.clone(),
                KoreEndpointSpec::Mosh(m) => m.host.clone(),
                KoreEndpointSpec::Unix { .. } => "local".to_string(),
            });
            (derived, first)
        }
    };

    let spec = KoreEndpointSpec::parse_or_host_port(&raw_url).map_err(|e| {
        crate::exit::CliExitError::usage(format!("invalid host endpoint '{raw_url}': {e}"))
    })?;
    let clean_url = match &spec {
        KoreEndpointSpec::Http(h) => h.base_url(),
        other => other.to_uri(),
    };
    let final_fp = match tls_fp
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| spec.tls_fingerprint())
    {
        Some(fp) => Some(
            normalize_tls_fingerprint(fp)
                .map_err(|e| crate::exit::CliExitError::usage(e.to_string()))?,
        ),
        None => None,
    };

    let entry = HostEntry {
        alias: alias.clone(),
        url: clean_url.clone(),
        token: token.unwrap_or_default(),
        node_ip: node_ip.unwrap_or_default(),
        tls_fingerprint: final_fp,
        endpoints: vec![clean_url],
        host_id: None,
        transport: Some(spec.transport_kind().as_str().to_string()),
        default,
    };
    cfg.add(entry.clone())?;
    cfg.save_default()?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&HostEntryPublic::from(&entry))?);
    } else {
        println!("saved host '{alias}' ({})", entry.url);
    }
    Ok(())
}

pub async fn cmd_pair(
    client: &KoreClient,
    name: Option<String>,
    ttl_s: Option<u64>,
    addrs: Vec<String>,
    transport: Option<String>,
    json_out: bool,
) -> Result<()> {
    let mut body = json!({});
    if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
        body["name"] = json!(n);
    }
    if let Some(ttl) = ttl_s {
        body["ttl_s"] = json!(ttl);
    }
    if !addrs.is_empty() {
        body["addrs"] = json!(addrs);
    }
    if let Some(tr) = transport.filter(|s| !s.trim().is_empty()) {
        body["transport"] = json!(tr);
    }
    let resp = client.api("POST", "/api/v2/pair", Some(&body)).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }
    if let Some(qr) = resp["qr_text"].as_str().filter(|s| !s.is_empty()) {
        println!("{qr}");
    }
    println!("Pairing URI:  {}", resp["uri"].as_str().unwrap_or(""));
    println!("Verify code:  {}", resp["verify_code"].as_str().unwrap_or(""));
    if let Some(fp) = resp["tls_fingerprint"].as_str().filter(|s| !s.is_empty()) {
        println!("TLS pin:      {fp}");
    }
    println!(
        "Expires in:   {}s (single-use; run `kore hosts add \"<URI>\"` on another device)",
        resp["ttl_s"].as_u64().unwrap_or(300)
    );
    Ok(())
}

pub fn cmd_hosts_rm(cfg: &mut HostsConfig, alias: &str, json_out: bool) -> Result<()> {
    if !cfg.remove(alias) {
        return Err(crate::exit::CliExitError::runtime(format!("host alias '{alias}' not found")).into());
    }
    cfg.save_default()?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"ok": true, "removed": alias}))?
        );
    } else {
        println!("removed host '{alias}'");
    }
    Ok(())
}

pub fn cmd_hosts_default(cfg: &mut HostsConfig, alias: &str, json_out: bool) -> Result<()> {
    cfg.set_default(alias)?;
    cfg.save_default()?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({"ok": true, "default": alias}))?
        );
    } else {
        println!("default host set to '{alias}'");
    }
    Ok(())
}

pub async fn cmd_whoami(
    client: &KoreClient,
    resolved: &ResolvedTarget,
    json_out: bool,
) -> Result<()> {
    let env_block = crate::hosts::effective_kore_block(resolved.explicit_server);
    let env_host = if resolved.explicit_server {
        None
    } else {
        std::env::var("KORE_HOST").ok().filter(|s| !s.trim().is_empty())
    };
    let host = client.host_info().await?;
    let out = json!({
        "server": resolved.server,
        "source": resolved.source,
        "node_ip": resolved.node_ip,
        "kore_block": env_block,
        "kore_host": env_host,
        "host": host,
    });
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("server: {} ({})", resolved.server, resolved.source);
        if let Some(ref n) = resolved.node_ip {
            println!("node:   {n}");
        }
        if let Some(ref b) = env_block {
            println!("block:  {b}");
        }
        if let Some(ref h) = env_host {
            println!("env:    KORE_HOST={h}");
        }
        let info = if host.get("host").is_some() { &host["host"] } else { &host };
        println!(
            "host:   {} ({}, {} blocks)",
            info["label"].as_str().unwrap_or(""),
            info["version"].as_str().unwrap_or(""),
            info["blocks"].as_u64().unwrap_or(0),
        );
    }
    Ok(())
}

pub async fn cmd_api_call(
    client: &KoreClient,
    method: &str,
    args_json: Option<&str>,
) -> Result<()> {
    let body: Value = match args_json {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|e| crate::exit::CliExitError::usage(format!("invalid JSON args: {e}")))?,
        _ => json!({}),
    };
    let path = format!("/api/v2/call/{}", crate::client::pct_encode(method));
    let resp = client.api("POST", &path, Some(&body)).await?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

fn format_api_list_human(resp: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(methods) = resp["methods"].as_object() {
        let mut names: Vec<&String> = methods.keys().collect();
        names.sort();
        for name in names {
            let spec = &methods[name];
            let desc = spec["description"]
                .as_str()
                .or_else(|| spec["summary"].as_str())
                .unwrap_or("");
            if !desc.is_empty() {
                lines.push(format!("{name:<28} {desc}"));
            } else {
                let surface = spec["surface"].as_str().unwrap_or("both");
                let ordered = if spec["ordered"].as_bool().unwrap_or(false) {
                    "ordered"
                } else {
                    "unordered"
                };
                lines.push(format!("{name:<28} ({surface}, {ordered})"));
            }
        }
    } else if let Some(methods) = resp["methods"].as_array() {
        for m in methods {
            lines.push(format!(
                "{:<28} {}",
                m["name"].as_str().unwrap_or(""),
                m["description"].as_str().unwrap_or(""),
            ));
        }
    }
    lines.join("\n")
}

fn find_api_method(resp: &Value, method: &str) -> Option<Value> {
    if let Some(methods) = resp["methods"].as_object() {
        if let Some(spec) = methods.get(method) {
            let mut entry = spec.clone();
            if let Some(obj) = entry.as_object_mut() {
                obj.entry("name".to_string()).or_insert_with(|| json!(method));
            }
            return Some(entry);
        }
    }
    if let Some(block_types) = resp["block_types"].as_object() {
        for (creator, bspec) in block_types {
            if let Some(rest) = method.strip_prefix(&format!("{creator}.")) {
                if let Some(ms) = bspec["methods"].as_object() {
                    if let Some(spec) = ms.get(rest) {
                        let mut entry = spec.clone();
                        if let Some(obj) = entry.as_object_mut() {
                            obj.entry("name".to_string()).or_insert_with(|| json!(method));
                        }
                        return Some(entry);
                    }
                }
            }
        }
    }
    resp["methods"]
        .as_array()
        .and_then(|arr| arr.iter().find(|m| m["name"].as_str() == Some(method)))
        .cloned()
}

pub async fn cmd_api_list(client: &KoreClient, json_out: bool) -> Result<()> {
    let resp = client.api("GET", "/api/v2/help", None).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }
    let text = format_api_list_human(&resp);
    if !text.is_empty() {
        println!("{text}");
    }
    Ok(())
}

pub async fn cmd_api_describe(
    client: &KoreClient,
    method: &str,
    json_out: bool,
) -> Result<()> {
    let resp = client.api("GET", "/api/v2/help", None).await?;
    let Some(entry) = find_api_method(&resp, method) else {
        return Err(
            crate::exit::CliExitError::not_found(format!("unknown method \"{method}\"")).into(),
        );
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&entry)?);
    } else {
        let name = entry["name"].as_str().unwrap_or(method);
        let desc = entry["description"]
            .as_str()
            .or_else(|| entry["summary"].as_str())
            .unwrap_or("");
        if !desc.is_empty() {
            println!("{name}\n  {desc}");
        } else {
            let surface = entry["surface"].as_str().unwrap_or("both");
            let ordered = entry["ordered"].as_bool().unwrap_or(false);
            println!("{name}\n  surface: {surface}\n  ordered: {ordered}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_host_port_ipv4_and_ipv6() {
        assert_eq!(parse_host_port("127.0.0.1:8080").unwrap(), ("127.0.0.1".into(), 8080));
        assert_eq!(parse_host_port("[::1]:3000").unwrap(), ("::1".into(), 3000));
        assert_eq!(
            crate::exit::classify_error(&parse_host_port("missing_port").unwrap_err()),
            crate::exit::EXIT_USAGE
        );
    }

    #[test]
    fn api_list_and_describe_handle_v2_1_methods_map_and_block_types() {
        let help = json!({
            "methods": {
                "server.whoami": { "ordered": false, "surface": "both" },
                "session.attach": { "ordered": true, "surface": "ws_only" }
            },
            "block_types": {
                "kore.terminal": {
                    "methods": {
                        "program_resume_records": {}
                    },
                    "events": {}
                }
            }
        });
        let list = format_api_list_human(&help);
        assert!(list.contains("server.whoami"));
        assert!(list.contains("session.attach"));
        assert!(list.find("server.whoami").unwrap() < list.find("session.attach").unwrap());

        let desc = find_api_method(&help, "server.whoami").expect("find method in map");
        assert_eq!(desc["name"], "server.whoami");
        assert_eq!(desc["surface"], "both");
        assert_eq!(desc["ordered"], false);

        let term_desc = find_api_method(&help, "kore.terminal.program_resume_records")
            .expect("find block_type method");
        assert_eq!(term_desc["name"], "kore.terminal.program_resume_records");
        assert!(find_api_method(&help, "nonexistent.method").is_none());
    }
}
