//! Browser/file open (`open`), `hosts add`, `pair`, `whoami`, and `api` command handlers.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::client::{HttpStatusError, KoreClient};
use crate::exit::{go_quote, CliExitError};
use crate::hosts::{HostEntry, HostEntryPublic, HostsConfig, ResolvedTarget};
use kore_proto::endpoint::{normalize_tls_fingerprint, KoreEndpointSpec};
use kore_proto::pairing::{KorePairingUri, PairClaimRequest, PairClaimResponse};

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

enum OpenTarget {
    Url(String),
    Dir { url: String, path: String },
    File { url: String, parent: String, selected: String },
}

/// Rex/Kore `kore open URL|FILE|DIR...`: validates all paths/URLs first, supports
/// URLs (opens BrowserView in Workbench), files AND directories (opens FilesView in Workbench),
/// respects `-C` / `KORE_CLIENT` via `v21.resolve_client(None)`, emits Rex's exact no-app-client
/// exit-3 message, and stays silent on stdout.
pub async fn cmd_open(
    v21: &crate::v21_rpc::V21Client,
    targets: &[String],
    focus_override: Option<bool>,
    verbose: u8,
) -> Result<()> {
    if targets.is_empty() {
        return Err(CliExitError::usage("requires at least 1 arg(s), only received 0").into());
    }
    // Pre-validate every argument before opening anything (Rex agent guide).
    let mut resolved_targets: Vec<OpenTarget> = Vec::with_capacity(targets.len());
    for raw in targets {
        let p = Path::new(raw);
        if let Ok(meta) = fs::metadata(p) {
            let abs = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            let abs_str = abs.display().to_string();
            let url = format!("file://{abs_str}");
            if meta.is_dir() {
                resolved_targets.push(OpenTarget::Dir { url, path: abs_str });
            } else {
                let parent = abs
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .map(|d| d.display().to_string())
                    .unwrap_or_else(|| "/".to_string());
                resolved_targets.push(OpenTarget::File {
                    url,
                    parent,
                    selected: abs_str,
                });
            }
        } else if has_url_scheme(raw) {
            resolved_targets.push(OpenTarget::Url(raw.clone()));
        } else {
            return Err(CliExitError::runtime(format!(
                "stat {raw}: no such file or directory"
            ))
            .into());
        }
    }

    // Resolve target app client via v2.1 `target.resolve([Client])` (honors `-C` / `KORE_CLIENT`).
    let app_client_id = match v21.resolve_client(None).await {
        Ok(ct) => match ct.client_id {
            Some(cid) => cid.0,
            None => {
                return Err(CliExitError::not_found(
                    "client target default not found: no app client is connected",
                )
                .into());
            }
        },
        Err(err) => {
            let msg_lc = err.to_string().to_ascii_lowercase();
            if crate::exit::classify_error(&err) == crate::exit::EXIT_NOT_FOUND
                && !msg_lc.contains("ambiguous")
            {
                return Err(CliExitError::not_found(
                    "client target default not found: no app client is connected",
                )
                .into());
            }
            return Err(err);
        }
    };
    let focus = focus_override.unwrap_or_else(|| {
        std::env::var("KORE_BLOCK")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .is_none()
    });
    for item in &resolved_targets {
        let (args, display_label) = match item {
            OpenTarget::Url(u) => (
                json!({
                    "url": u,
                    "is_dir": false,
                    "is_file": false,
                    "focus": focus,
                }),
                u.as_str(),
            ),
            OpenTarget::Dir { url, path } => (
                json!({
                    "url": url,
                    "path": path,
                    "is_dir": true,
                    "is_file": false,
                    "focus": focus,
                }),
                path.as_str(),
            ),
            OpenTarget::File {
                url,
                parent,
                selected,
            } => (
                json!({
                    "url": url,
                    "path": parent,
                    "selected_file": selected,
                    "is_dir": false,
                    "is_file": true,
                    "focus": focus,
                }),
                selected.as_str(),
            ),
        };
        let req = json!({
            "client_id": app_client_id,
            "action": "app.open",
            "args": args,
        });
        let _ = v21
            .call_raw("client.perform", Some(&req), kore_proto::object_model::CliCommand::Api)
            .await?;
        if verbose > 0 {
            eprintln!("opened {display_label}");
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
            let bid = b["id"]
                .as_str()
                .or_else(|| b["block_id"].as_str())
                .unwrap_or(blk_id)
                .to_string();
            let sid = b["session_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let wid = b["window_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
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
            if let Some(s) = sid {
                obj["session_id"] = json!(s);
            }
            if let Some(w) = wid {
                obj["window_id"] = json!(w);
            }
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
        println!("session: {}", sid.as_deref().unwrap_or("-"));
        println!("window: {}", wid.as_deref().unwrap_or("-"));
        println!("block: {bid}");
    } else {
        println!("session: -");
        println!("window: -");
        println!("block: -");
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
