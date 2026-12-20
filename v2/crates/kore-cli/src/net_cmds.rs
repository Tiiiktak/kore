#![allow(dead_code)]
//! File transfer (`cp`), browser/file open (`open`), `whoami`, and `api` command handlers.

use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::client::{HttpStatusError, KoreClient};
use crate::exit::{go_quote, CliExitError};
use crate::hosts::{HostEntry, HostEntryPublic, HostsConfig, ResolvedTarget};
use kore_proto::endpoint::{normalize_tls_fingerprint, KoreEndpointSpec};
use kore_proto::pairing::{KorePairingUri, PairClaimRequest, PairClaimResponse};

const READ_CHUNK_SIZE: usize = 65_536;
const UPLOAD_CHUNK_SIZE: usize = 262_144;

/// Parsed `cp` path operand: either local or remote (`:path` or `HOSTLABEL:path`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpOperand {
    Local(String),
    Remote {
        host_label: Option<String>,
        path: String,
    },
}

/// Parse a `cp` operand using Rex's rules:
/// - `:path` -> remote on default/`-S` server
/// - `LABEL:path` where `LABEL` matches a known host in `cfg` (case-insensitive) -> remote on `LABEL`
/// - anything else -> local path
pub fn parse_cp_operand(raw: &str, cfg: &HostsConfig) -> CpOperand {
    if let Some(rest) = raw.strip_prefix(':') {
        return CpOperand::Remote {
            host_label: None,
            path: rest.to_string(),
        };
    }
    if let Some((prefix, rest)) = raw.split_once(':') {
        if !prefix.is_empty() && !prefix.contains('/') && !prefix.contains('\\') {
            if let Some(entry) = cfg.find(prefix) {
                return CpOperand::Remote {
                    host_label: Some(entry.alias.clone()),
                    path: rest.to_string(),
                };
            }
        }
    }
    CpOperand::Local(raw.to_string())
}

async fn upload_single_file(
    client: &KoreClient,
    local: &Path,
    remote: &str,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    let mut file = File::open(local).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            anyhow::Error::from(CliExitError::runtime(format!(
                "stat {}: no such file or directory",
                local.display()
            )))
        } else {
            anyhow::Error::from(CliExitError::runtime(format!(
                "open {}: {e}",
                local.display()
            )))
        }
    })?;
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
    if progress {
        eprintln!("{} -> :{remote} ({offset} bytes)", local.display());
    }
    Ok(())
}

async fn upload_dir_recursive(
    client: &KoreClient,
    local_dir: &Path,
    remote_dir: &str,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    let mut stack: Vec<(PathBuf, String)> = vec![(local_dir.to_path_buf(), remote_dir.to_string())];
    while let Some((cur_local, cur_remote)) = stack.pop() {
        client.fs_mkdir(&cur_remote, node).await?;
        for entry in fs::read_dir(&cur_local)
            .with_context(|| format!("read directory {}", cur_local.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let next_remote = format!("{}/{}", cur_remote.trim_end_matches('/'), name);
            let meta = fs::metadata(&path)?;
            if meta.is_dir() {
                stack.push((path, next_remote));
            } else if meta.is_file() {
                upload_single_file(client, &path, &next_remote, node, progress).await?;
            }
        }
    }
    Ok(())
}

async fn download_single_file(
    client: &KoreClient,
    remote: &str,
    local_path: &Path,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    let mut offset: u64 = 0;
    let mut file: Option<File> = None;
    loop {
        let resp = match client.fs_readb(remote, offset, READ_CHUNK_SIZE, node).await {
            Ok(v) => v,
            Err(err) => {
                if let Some(he) = err.downcast_ref::<HttpStatusError>() {
                    if he.status == 404 || he.status == 400 {
                        return Err(CliExitError::runtime(format!(
                            "not found: stat {remote}: no such file or directory"
                        ))
                        .into());
                    }
                }
                return Err(err);
            }
        };
        if file.is_none() {
            if let Some(parent) = local_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            file = Some(
                File::create(local_path)
                    .with_context(|| format!("create local file {}", local_path.display()))?,
            );
        }
        let b64 = resp["data"].as_str().unwrap_or("");
        let chunk = B64.decode(b64).context("decode base64 chunk from fs/readb")?;
        if !chunk.is_empty() {
            file.as_mut().unwrap().write_all(&chunk)?;
            offset += chunk.len() as u64;
        }
        if resp["eof"].as_bool().unwrap_or(false) || chunk.is_empty() {
            break;
        }
    }
    if let Some(mut f) = file {
        f.flush()?;
    }
    if progress {
        eprintln!(":{remote} -> {} ({offset} bytes)", local_path.display());
    }
    Ok(())
}

async fn download_dir_recursive(
    client: &KoreClient,
    remote_dir: &str,
    local_dir: &Path,
    node: Option<&str>,
    progress: bool,
) -> Result<()> {
    let mut stack: Vec<(String, PathBuf)> = vec![(remote_dir.to_string(), local_dir.to_path_buf())];
    while let Some((cur_remote, cur_local)) = stack.pop() {
        fs::create_dir_all(&cur_local)?;
        let resp = client.fs_list(&cur_remote, node).await?;
        let entries = resp["entries"].as_array().cloned().unwrap_or_default();
        for ent in entries {
            let name = ent["name"].as_str().unwrap_or("");
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let is_dir = ent["is_dir"].as_bool().unwrap_or(false)
                || ent["kind"].as_str() == Some("dir");
            let next_remote = format!("{}/{}", cur_remote.trim_end_matches('/'), name);
            let next_local = cur_local.join(name);
            if is_dir {
                stack.push((next_remote, next_local));
            } else {
                download_single_file(client, &next_remote, &next_local, node, progress).await?;
            }
        }
    }
    Ok(())
}

fn client_for_host_entry(
    entry: &HostEntry,
    token_override: Option<&str>,
    node_override: Option<&str>,
    timeout: Duration,
    autostart: bool,
) -> Result<KoreClient> {
    let tok = token_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| entry.token.clone());
    let node = node_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            let n = entry.node_ip.trim();
            if n.is_empty() { None } else { Some(n.to_string()) }
        });
    KoreClient::with_transport(
        entry.primary_endpoint(),
        tok,
        node,
        None,
        entry.tls_fingerprint.as_deref(),
        timeout,
        autostart,
    )
}

#[allow(clippy::too_many_arguments)]
pub async fn cmd_cp(
    default_client: &KoreClient,
    args: &[String],
    recursive: bool,
    progress: bool,
    session: Option<&str>,
    node: Option<&str>,
    cfg: &HostsConfig,
    token_override: Option<&str>,
    timeout: Duration,
    autostart: bool,
) -> Result<()> {
    if args.len() < 2 {
        return Err(CliExitError::usage(format!(
            "requires at least 2 arg(s), only received {}",
            args.len()
        ))
        .into());
    }
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }

    let sources_raw = &args[..args.len() - 1];
    let dest_raw = &args[args.len() - 1];
    let src_ops: Vec<CpOperand> = sources_raw.iter().map(|s| parse_cp_operand(s, cfg)).collect();
    let dst_op = parse_cp_operand(dest_raw, cfg);

    let all_src_remote = src_ops.iter().all(|o| matches!(o, CpOperand::Remote { .. }));
    let any_src_remote = src_ops.iter().any(|o| matches!(o, CpOperand::Remote { .. }));
    let dst_remote = matches!(dst_op, CpOperand::Remote { .. });

    if any_src_remote != all_src_remote || all_src_remote == dst_remote {
        return Err(CliExitError::usage(
            "exactly one side (SOURCE... or DEST) must be remote (:path or LABEL:path)",
        )
        .into());
    }

    // Resolve optional HOSTLABEL:path client
    let mut remote_label: Option<String> = None;
    for op in src_ops.iter().chain(std::iter::once(&dst_op)) {
        if let CpOperand::Remote {
            host_label: Some(lbl),
            ..
        } = op
        {
            if let Some(ref prev) = remote_label {
                if !prev.eq_ignore_ascii_case(lbl) {
                    return Err(CliExitError::usage(
                        "cannot copy between different remote hosts in one command",
                    )
                    .into());
                }
            } else {
                remote_label = Some(lbl.clone());
            }
        }
    }
    let label_client = match remote_label.as_deref().and_then(|l| cfg.find(l)) {
        Some(entry) => Some(client_for_host_entry(
            entry,
            token_override,
            node,
            timeout,
            autostart,
        )?),
        None => None,
    };
    let client = label_client.as_ref().unwrap_or(default_client);

    if all_src_remote {
        let CpOperand::Local(dst_local) = dst_op else {
            unreachable!();
        };
        let dst_path = Path::new(&dst_local);
        if src_ops.len() > 1 && !dst_path.is_dir() {
            return Err(CliExitError::usage(format!(
                "destination {dst_local} must be a directory when copying multiple sources"
            ))
            .into());
        }
        for op in src_ops {
            let CpOperand::Remote { path: remote, .. } = op else {
                unreachable!();
            };
            let is_remote_dir = client.fs_list(&remote, node).await.is_ok();
            if is_remote_dir {
                if !recursive {
                    return Err(CliExitError::usage(format!(
                        "{remote}: is a directory; copying one needs recursion"
                    ))
                    .into());
                }
                let target_dir = if dst_path.is_dir() {
                    let fname = Path::new(&remote)
                        .file_name()
                        .ok_or_else(|| anyhow!("cannot infer directory name from '{remote}'"))?;
                    dst_path.join(fname)
                } else {
                    dst_path.to_path_buf()
                };
                download_dir_recursive(client, &remote, &target_dir, node, progress).await?;
            } else {
                let target_file = if dst_path.is_dir() || dst_local.ends_with('/') {
                    let fname = Path::new(&remote)
                        .file_name()
                        .ok_or_else(|| anyhow!("cannot infer filename from remote path '{remote}'"))?;
                    dst_path.join(fname)
                } else {
                    dst_path.to_path_buf()
                };
                download_single_file(client, &remote, &target_file, node, progress).await?;
            }
        }
    } else {
        let CpOperand::Remote {
            path: remote_dest, ..
        } = dst_op
        else {
            unreachable!();
        };
        // Pre-validate every local source before transferring anything.
        let mut local_sources: Vec<(PathBuf, bool)> = Vec::with_capacity(src_ops.len());
        for op in src_ops {
            let CpOperand::Local(src_str) = op else {
                unreachable!();
            };
            let p = Path::new(&src_str);
            let meta = fs::metadata(p).map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    anyhow::Error::from(CliExitError::runtime(format!(
                        "stat {src_str}: no such file or directory"
                    )))
                } else {
                    anyhow::Error::from(CliExitError::runtime(format!("stat {src_str}: {e}")))
                }
            })?;
            if meta.is_dir() && !recursive {
                return Err(CliExitError::usage(format!(
                    "{src_str}: is a directory; copying one needs recursion"
                ))
                .into());
            }
            local_sources.push((p.to_path_buf(), meta.is_dir()));
        }

        let remote_is_dir =
            remote_dest.ends_with('/') || client.fs_list(&remote_dest, node).await.is_ok();
        let multi = local_sources.len() > 1;
        for (local_path, is_dir) in local_sources {
            let target_remote = if multi || remote_is_dir {
                let fname = local_path
                    .file_name()
                    .ok_or_else(|| anyhow!("cannot infer filename from {}", local_path.display()))?
                    .to_string_lossy();
                format!("{}/{}", remote_dest.trim_end_matches('/'), fname)
            } else {
                remote_dest.clone()
            };
            if is_dir {
                upload_dir_recursive(client, &local_path, &target_remote, node, progress).await?;
            } else {
                upload_single_file(client, &local_path, &target_remote, node, progress).await?;
            }
        }
    }
    Ok(())
}

/// Return true if `s` starts with an RFC 3986 URI scheme (`https:`, `mailto:`, etc.).
pub fn has_url_scheme(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    if scheme.is_empty() || rest.is_empty() {
        return false;
    }
    let mut chars = scheme.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
    first_ok
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// Rex-parity `kore open URL|FILE...`: validates all paths/URLs first, supports multiple
/// targets, emits Rex's exact no-app-client exit-3 message, and stays silent on stdout.
pub async fn cmd_open(client: &KoreClient, targets: &[String], verbose: u8) -> Result<()> {
    if targets.is_empty() {
        return Err(CliExitError::usage("requires at least 1 arg(s), only received 0").into());
    }
    // Pre-validate every argument before opening anything (Rex agent guide).
    let mut resolved_targets: Vec<String> = Vec::with_capacity(targets.len());
    for raw in targets {
        let p = Path::new(raw);
        if let Ok(meta) = fs::metadata(p) {
            if meta.is_dir() {
                return Err(CliExitError::usage(format!(
                    "cannot open directory {}",
                    go_quote(raw)
                ))
                .into());
            }
            let abs = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            resolved_targets.push(format!("file://{}", abs.display()));
        } else if has_url_scheme(raw) {
            resolved_targets.push(raw.clone());
        } else {
            return Err(CliExitError::runtime(format!(
                "stat {raw}: no such file or directory"
            ))
            .into());
        }
    }

    // Rex: with no app client connected, `open` fails before sending anything.
    // v2.1 lists clients over `client.list` (`GET /api/v2/clients`) and dispatches `client.perform`.
    let list = client.api("GET", "/api/v2/clients", None).await?;
    let target_client_id = list["clients"].as_array().and_then(|cs| {
        cs.iter()
            .find(|c| {
                c["info"]["kind"].as_str() == Some("app")
                    && c["connection_state"].as_str().unwrap_or("connected") == "connected"
            })
            .and_then(|c| c["client_id"].as_str())
            .map(ToString::to_string)
    });
    let Some(app_client_id) = target_client_id else {
        return Err(CliExitError::not_found(
            "client target default not found: no app client is connected",
        )
        .into());
    };
    for item in &resolved_targets {
        let _ = client.open_url(&app_client_id, item).await?;
        if verbose > 0 {
            eprintln!("opened {item}");
        }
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
                .map_err(|_| CliExitError::usage("invalid JSON in argument"))?,
        ),
        None => None,
    };
    let resp = client.api(method, path, body.as_ref()).await?;
    println!("{}", serde_json::to_string_pretty(&resp)?);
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
            ..Default::default()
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
                KoreEndpointSpec::Relay(r) => r.host_id.clone(),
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
        ..Default::default()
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

pub async fn cmd_whoami(
    client: &KoreClient,
    resolved: &ResolvedTarget,
    json_out: bool,
) -> Result<()> {
    let status = match client.call_method("server.status", json!({})).await {
        Ok(v) => v,
        Err(err) => {
            // Fall back to GET /api/v2/host only if server.status is not found (older daemon);
            // propagate connection/auth errors so unreachable exits 4 with nothing on stdout.
            if err
                .downcast_ref::<HttpStatusError>()
                .is_some_and(|he| he.status == 404)
            {
                let h = client.host_info().await?;
                let info = if h.get("host").is_some() { &h["host"] } else { &h };
                json!({
                    "pid": 0,
                    "instance_id": info["boot_id"].as_str().unwrap_or(""),
                    "host_id": info["host_id"].as_str().unwrap_or(""),
                    "started_at": "1970-01-01T00:00:00Z",
                    "kore_version": info["version"].as_str().unwrap_or(kore_proto::APP_VERSION),
                    "api_revision": kore_proto::API_REVISION,
                    "exit_empty": false,
                    "session_count": info["blocks"].as_u64().unwrap_or(0),
                    "tailscale": { "state": "disabled", "allow_tailnet_members": false },
                })
            } else {
                return Err(err);
            }
        }
    };
    let who = client
        .call_method("server.whoami", json!({}))
        .await
        .unwrap_or_else(|_| json!({}));

    let transport = who["transport"]
        .as_str()
        .unwrap_or(if resolved.server.starts_with("unix://") {
            "unix"
        } else {
            "tcp"
        });
    #[cfg(unix)]
    let (default_uid, default_gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    #[cfg(not(unix))]
    let (default_uid, default_gid) = (0u32, 0u32);

    let principal = if who.get("principal").is_some_and(Value::is_object) {
        who["principal"].clone()
    } else {
        json!({
            "kind": if transport == "unix" { "peer" } else { "token" },
            "transport": transport,
            "display": if transport == "unix" { format!("uid {default_uid}") } else { "bearer token".into() },
            "remote_addr": if transport == "unix" { "@" } else { "tcp" },
            "uid": default_uid,
            "gid": default_gid,
            "pid": std::process::id(),
        })
    };
    let account = who["account"]
        .as_str()
        .map(String::from)
        .or_else(|| std::env::var("USER").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| {
            if default_uid == 0 {
                "root".into()
            } else {
                format!("uid {default_uid}")
            }
        });

    let pid = status["pid"].as_u64().unwrap_or(0);
    let instance_id = status["instance_id"]
        .as_str()
        .or_else(|| status["boot_id"].as_str())
        .unwrap_or("");
    let host_id = status["host_id"]
        .as_str()
        .or_else(|| who["host_id"].as_str())
        .unwrap_or("");
    let started_at = status["started_at"]
        .as_str()
        .unwrap_or("1970-01-01T00:00:00Z");
    let kore_version = status["kore_version"]
        .as_str()
        .or_else(|| status["version"].as_str())
        .unwrap_or(kore_proto::APP_VERSION);
    let api_revision = status["api_revision"]
        .as_u64()
        .unwrap_or(u64::from(kore_proto::API_REVISION));
    let exit_empty = status["exit_empty"].as_bool().unwrap_or(false);
    let session_count = status["session_count"].as_u64().unwrap_or(0);
    let tailscale = if status.get("tailscale").is_some_and(Value::is_object) {
        status["tailscale"].clone()
    } else {
        json!({ "state": "disabled", "allow_tailnet_members": false })
    };

    // Only report terminal location IDs if KORE_BLOCK exists on the connected server.
    let env_block = crate::hosts::effective_kore_block(resolved.explicit_server);
    let live_location = match env_block.as_deref() {
        Some(blk_id) => client.get_block(blk_id, None).await.ok().map(|resp| {
            let b = if resp.get("block").is_some() {
                &resp["block"]
            } else {
                &resp
            };
            let bid = b["id"].as_str().unwrap_or(blk_id).to_string();
            let sid = b["session_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&bid)
                .to_string();
            let wid = b["window_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&sid)
                .to_string();
            (sid, wid, bid)
        }),
        None => None,
    };

    if json_out {
        let mut obj = json!({
            "principal": principal,
            "account": account,
            "endpoint": resolved.server,
            "pid": pid,
            "instance_id": instance_id,
            "host_id": host_id,
            "started_at": started_at,
            "kore_version": kore_version,
            "api_revision": api_revision,
            "exit_empty": exit_empty,
            "session_count": session_count,
            "tailscale": tailscale,
        });
        if let Some((sid, wid, bid)) = live_location {
            obj["session_id"] = json!(sid);
            obj["window_id"] = json!(wid);
            obj["block_id"] = json!(bid);
        }
        println!("{}", serde_json::to_string_pretty(&obj)?);
        return Ok(());
    }

    let p_display = principal["display"].as_str().unwrap_or("unknown");
    let p_transport = principal["transport"].as_str().unwrap_or(transport);
    let auth_kind = if p_transport == "unix" {
        "peer_credentials"
    } else {
        "bearer_token"
    };
    let ts_state = tailscale["state"].as_str().unwrap_or("disabled");
    println!("you: {p_display} over {p_transport}, acting as {account}");
    println!("endpoint: {}", resolved.server);
    println!("listener: {} ({p_transport}, {auth_kind}, primary)", resolved.server);
    println!("pid: {pid}");
    println!("instance: {instance_id}");
    println!("host: {host_id}");
    println!("started: {started_at}");
    println!("version: {kore_version}");
    println!("api: revision {api_revision} (supports 0 to {api_revision})");
    println!("exit-empty: {exit_empty}");
    println!("sessions: {session_count}");
    println!("tailscale: {ts_state}");
    if let Some((sid, wid, bid)) = live_location {
        println!("session: {sid}");
        println!("window: {wid}");
        println!("block: {bid}");
    } else {
        println!("session: -");
        println!("window: -");
        println!("block: -");
    }
    Ok(())
}

pub async fn cmd_api_call(
    client: &KoreClient,
    method: &str,
    args_json: Option<&str>,
    session: Option<&str>,
) -> Result<()> {
    if let Some(s) = session {
        crate::exit::validate_target(s)?;
    }
    let raw_text: Option<String> = match args_json {
        Some("-") => {
            let mut buf = String::new();
            io::stdin().read_to_string(&mut buf)?;
            Some(buf)
        }
        Some(arg) if arg.starts_with('@') => {
            let file_path = &arg[1..];
            let content = fs::read_to_string(file_path)
                .map_err(|e| CliExitError::runtime(format!("read {file_path}: {e}")))?;
            Some(content)
        }
        Some(raw) => Some(raw.to_string()),
        None => None,
    };
    let body: Value = match raw_text.as_deref() {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|_| CliExitError::usage("invalid JSON in argument"))?,
        _ => json!({}),
    };
    let path = format!("/api/v2/call/{}", crate::client::pct_encode(method));
    let resp = client.api("POST", &path, Some(&body)).await?;
    if io::stdout().is_terminal() {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("{}", serde_json::to_string(&resp)?);
    }
    Ok(())
}

fn format_api_list_sections(resp: &Value) -> (String, String) {
    let mut server_lines = Vec::new();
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
                server_lines.push(format!("{name:<28} {desc}"));
            } else {
                let surface = spec["surface"].as_str().unwrap_or("both");
                let ordered = if spec["ordered"].as_bool().unwrap_or(false) {
                    "ordered"
                } else {
                    "unordered"
                };
                server_lines.push(format!("{name:<28} ({surface}, {ordered})"));
            }
        }
    } else if let Some(methods) = resp["methods"].as_array() {
        for m in methods {
            server_lines.push(format!(
                "{:<28} {}",
                m["name"].as_str().unwrap_or(""),
                m["description"].as_str().unwrap_or(""),
            ));
        }
    }

    let mut block_entries: Vec<(String, String)> = Vec::new();
    if let Some(block_types) = resp["block_types"].as_object() {
        let mut creators: Vec<&String> = block_types.keys().collect();
        creators.sort();
        for creator in creators {
            let bspec = &block_types[creator];
            let methods_map = bspec["methods"]
                .as_object()
                .or_else(|| bspec["api"]["methods"].as_object());
            if let Some(ms) = methods_map {
                let mut mnames: Vec<&String> = ms.keys().collect();
                mnames.sort();
                for mname in mnames {
                    let mspec = &ms[mname];
                    let desc = mspec["description"]
                        .as_str()
                        .or_else(|| mspec["summary"].as_str())
                        .unwrap_or("")
                        .to_string();
                    block_entries.push((format!("{creator}.{mname}"), desc));
                }
            }
        }
    }
    let block_lines: Vec<String> = block_entries
        .into_iter()
        .map(|(full, desc)| format!("{full:<42} {desc}"))
        .collect();

    (server_lines.join("\n"), block_lines.join("\n"))
}

#[cfg(test)]
fn format_api_list_human(resp: &Value) -> String {
    let (srv, blk) = format_api_list_sections(resp);
    if blk.is_empty() {
        srv
    } else {
        format!("{srv}\n\nBlock methods:\n{blk}")
    }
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
                let methods_map = bspec["methods"]
                    .as_object()
                    .or_else(|| bspec["api"]["methods"].as_object());
                if let Some(ms) = methods_map {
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

fn api_method_names(resp: &Value) -> Vec<String> {
    let mut names = if let Some(methods) = resp["methods"].as_object() {
        let mut n: Vec<String> = methods.keys().cloned().collect();
        n.sort();
        n
    } else if let Some(methods) = resp["methods"].as_array() {
        methods
            .iter()
            .filter_map(|m| m["name"].as_str().map(String::from))
            .collect()
    } else {
        Vec::new()
    };
    if let Some(block_types) = resp["block_types"].as_object() {
        let mut creators: Vec<&String> = block_types.keys().collect();
        creators.sort();
        for creator in creators {
            let bspec = &block_types[creator];
            let methods_map = bspec["methods"]
                .as_object()
                .or_else(|| bspec["api"]["methods"].as_object());
            if let Some(ms) = methods_map {
                let mut mnames: Vec<&String> = ms.keys().collect();
                mnames.sort();
                for mname in mnames {
                    names.push(format!("{creator}.{mname}"));
                }
            }
        }
    }
    names
}

pub async fn cmd_api_list(
    v21: &crate::v21_rpc::V21Client,
    session: Option<&str>,
    quiet: bool,
    json_out: bool,
) -> Result<()> {
    let resp = if let Some(sq) = session {
        let st = v21.resolve_session(Some(sq)).await?;
        let sid = st
            .session_id
            .ok_or_else(|| CliExitError::not_found("session target not found"))?;
        v21.call_raw(
            "session.help",
            Some(&json!({ "session_id": sid })),
            kore_proto::object_model::CliCommand::Api,
        )
        .await?
    } else {
        v21.call_raw(
            "help.all",
            Some(&json!({})),
            kore_proto::object_model::CliCommand::Api,
        )
        .await?
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }
    if quiet {
        for name in api_method_names(&resp) {
            println!("{name}");
        }
        return Ok(());
    }
    let (server_text, block_text) = format_api_list_sections(&resp);
    println!("{:<28} DESCRIPTION", "METHOD");
    if !server_text.is_empty() {
        println!("{server_text}");
    }
    if !block_text.is_empty() {
        println!("\nBlock methods:");
        println!("{:<42} DESCRIPTION", "METHOD");
        println!("{block_text}");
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
        return Err(CliExitError::not_found(format!(
            "API method {} not found. Run kore api list",
            go_quote(method)
        ))
        .into());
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
            if let Some(inv) = entry.get("invoke").and_then(|v| v.get("method")).and_then(Value::as_str) {
                println!("  invoke: {inv}");
            }
            if let Some(inp) = entry.get("input_schema").or_else(|| entry.get("args_schema")) {
                if let Some(props) = inp.get("properties").and_then(Value::as_object) {
                    if !props.is_empty() {
                        let keys: Vec<&str> = props.keys().map(String::as_str).collect();
                        println!("  inputs: {}", keys.join(", "));
                    }
                }
            }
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
    fn cp_operand_parses_colon_host_label_and_local_paths() {
        let mut cfg = HostsConfig::default();
        cfg.hosts.push(HostEntry {
            id: "host:1".into(),
            alias: "devbox".into(),
            url: "http://127.0.0.1:8198".into(),
            endpoints: vec!["http://127.0.0.1:8198".into()],
            icon: None,
            added_from: "local".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            token: String::new(),
            node_ip: String::new(),
            default: false,
            ..Default::default()
        });

        assert_eq!(
            parse_cp_operand(":/tmp/a.txt", &cfg),
            CpOperand::Remote { host_label: None, path: "/tmp/a.txt".into() }
        );
        assert_eq!(
            parse_cp_operand("DEVBOX:foo/bar.txt", &cfg),
            CpOperand::Remote { host_label: Some("devbox".into()), path: "foo/bar.txt".into() }
        );
        // Unknown label prefix is treated as a local path (matching Rex §A.11)
        assert_eq!(
            parse_cp_operand("unknownhost:foo.txt", &cfg),
            CpOperand::Local("unknownhost:foo.txt".into())
        );
        assert_eq!(
            parse_cp_operand("./local/file.txt", &cfg),
            CpOperand::Local("./local/file.txt".into())
        );
    }

    #[test]
    fn url_scheme_detection() {
        assert!(has_url_scheme("https://example.com"));
        assert!(has_url_scheme("mailto:user@example.com"));
        assert!(has_url_scheme("custom+scheme://foo"));
        assert!(!has_url_scheme("not-a-url"));
        assert!(!has_url_scheme(":missing-scheme"));
        assert!(!has_url_scheme("123:bad"));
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
