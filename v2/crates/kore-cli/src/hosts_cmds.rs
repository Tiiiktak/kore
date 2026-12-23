//! Rex-parity `kore hosts` subcommands (`list`, `add`, `edit`, `remove`, `check`, and `[Kore-only] default`).
//!
//! Matches Rex semantics: `hosts` ignores `-S` / `KORE_SERVER`, matches labels
//! case-insensitively, exits `1` for unknown host labels, and NEVER exposes bearer tokens
//! in `hosts list --json`, `hosts check --json`, or human output.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use futures_util::future::join_all;
use serde::Serialize;
use serde_json::json;

use crate::client::{HttpStatusError, KoreClient};
use crate::exit::{go_quote, CliExitError};
use crate::hosts::{
    default_runtime_dir, discover_local_uds, HostEntry, HostsConfig, HostsListEntry, HostsListHome,
    HostsListOutput,
};

fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    kore_proto::rfc3339_from_unix(secs)
}

fn local_hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".into())
}

/// Build the Rex-parity sanitized `hosts list` structure (zero token fields).
pub fn build_hosts_list_output(cfg: &HostsConfig) -> HostsListOutput {
    let local_uds = discover_local_uds();
    let default_sock = default_runtime_dir().join("daemon.sock");
    let (endpoint, reached) = match local_uds {
        Some(sock) => (format!("unix://{}", sock.display()), true),
        None => (format!("unix://{}", default_sock.display()), false),
    };
    let hosts = cfg
        .hosts
        .iter()
        .map(|h| HostsListEntry {
            host: h.to_sanitized(),
            from: "home".to_string(),
            held: false,
        })
        .collect();
    HostsListOutput {
        home: HostsListHome {
            label: String::new(),
            endpoint,
            this_machine: true,
            reached,
        },
        hosts,
        warnings: Vec::new(),
    }
}

/// Format `hosts list` human output matching Rex 1.0.1.
pub fn format_hosts_list_human(cfg: &HostsConfig) -> String {
    if cfg.hosts.is_empty() {
        return "No hosts. Add one with: kore hosts add LABEL ENDPOINT".to_string();
    }
    let rows: Vec<(String, String, &'static str)> = cfg
        .hosts
        .iter()
        .map(|h| {
            let eps = h.effective_endpoints().join(", ");
            (h.alias.clone(), eps, "stored")
        })
        .collect();
    let w_label = rows
        .iter()
        .map(|r| r.0.len())
        .max()
        .unwrap_or(0)
        .max("LABEL".len());
    let w_ep = rows
        .iter()
        .map(|r| r.1.len())
        .max()
        .unwrap_or(0)
        .max("ENDPOINTS".len());

    let mut out = format!("{:<w_label$}  {:<w_ep$}  SOURCE", "LABEL", "ENDPOINTS");
    for (lbl, eps, src) in rows {
        out.push_str(&format!("\n{lbl:<w_label$}  {eps:<w_ep$}  {src}"));
    }
    out
}

/// Probe live cluster peers from the local Hub UDS daemon (best-effort, <=250ms).
async fn probe_local_cluster_peers() -> Vec<HostsListEntry> {
    let Some(sock) = discover_local_uds() else {
        return Vec::new();
    };
    let Ok(client) = KoreClient::with_transport(
        format!("unix://{}", sock.display()),
        String::new(),
        None,
        None,
        None,
        Duration::from_millis(250),
        false,
    ) else {
        return Vec::new();
    };
    let Ok(resp) = client.api("GET", "/api/v2/peers", None).await else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let Some(peers) = resp["peers"].as_array() else {
        return out;
    };
    for p in peers {
        let label = p["label"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| p["hostname"].as_str().filter(|s| !s.trim().is_empty()))
            .or_else(|| p["node_ip"].as_str())
            .unwrap_or("")
            .to_string();
        if label.is_empty() {
            continue;
        }
        let ep = p["base_url"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .or_else(|| p["node_ip"].as_str().map(ToString::to_string))
            .unwrap_or_default();
        let entry = HostEntry {
            id: p["host_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("cluster:{label}")),
            alias: label,
            url: ep.clone(),
            endpoints: if ep.is_empty() { Vec::new() } else { vec![ep] },
            node_ip: p["node_ip"].as_str().unwrap_or("").to_string(),
            added_from: "cluster".to_string(),
            updated_at: now_rfc3339(),
            ..Default::default()
        };
        out.push(HostsListEntry {
            host: entry.to_sanitized(),
            from: "cluster".to_string(),
            held: p["online"].as_bool().unwrap_or(false),
        });
    }
    out
}

pub async fn cmd_hosts_list(cfg: &HostsConfig, json_out: bool) -> Result<()> {
    let cluster_peers = probe_local_cluster_peers().await;
    if json_out {
        let mut out = build_hosts_list_output(cfg);
        let existing: std::collections::HashSet<String> = out
            .hosts
            .iter()
            .map(|h| h.host.label.to_ascii_lowercase())
            .collect();
        for cp in cluster_peers {
            if !existing.contains(&cp.host.label.to_ascii_lowercase()) {
                out.hosts.push(cp);
            }
        }
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        if cfg.hosts.is_empty() && cluster_peers.is_empty() {
            println!("{}", format_hosts_list_human(cfg));
            return Ok(());
        }
        let mut rows: Vec<(String, String, String)> = cfg
            .hosts
            .iter()
            .map(|h| {
                (
                    h.alias.clone(),
                    h.effective_endpoints().join(", "),
                    "stored".to_string(),
                )
            })
            .collect();
        let existing: std::collections::HashSet<String> = rows
            .iter()
            .map(|r| r.0.to_ascii_lowercase())
            .collect();
        for cp in cluster_peers {
            if !existing.contains(&cp.host.label.to_ascii_lowercase()) {
                let status = if cp.held { "cluster (online)" } else { "cluster (offline)" };
                rows.push((
                    cp.host.label,
                    cp.host.endpoints.join(", "),
                    status.to_string(),
                ));
            }
        }
        let w_label = rows.iter().map(|r| r.0.len()).max().unwrap_or(0).max("LABEL".len());
        let w_ep = rows.iter().map(|r| r.1.len()).max().unwrap_or(0).max("ENDPOINTS".len());
        println!("{:<w_label$}  {:<w_ep$}  SOURCE", "LABEL", "ENDPOINTS");
        for (lbl, eps, src) in rows {
            println!("{lbl:<w_label$}  {eps:<w_ep$}  {src}");
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_hosts_add(
    cfg: &mut HostsConfig,
    label: String,
    endpoints: Vec<String>,
    icon: Option<String>,
    token: Option<String>,
    node_ip: Option<String>,
    default: bool,
) -> Result<()> {
    let trimmed_label = label.trim().to_string();
    if trimmed_label.is_empty() {
        return Err(CliExitError::usage("host label must not be empty").into());
    }
    if trimmed_label.chars().count() > 64 {
        return Err(CliExitError::usage("host label must be at most 64 characters").into());
    }
    let clean_eps: Vec<String> = endpoints
        .into_iter()
        .map(|e| e.trim().trim_end_matches('/').to_string())
        .filter(|e| !e.is_empty())
        .collect();
    if clean_eps.is_empty() {
        return Err(CliExitError::usage("at least one endpoint is required").into());
    }
    if let Some(existing) = cfg.find(&trimmed_label) {
        let existing_ep = existing.primary_endpoint();
        let new_ep = &clean_eps[0];
        return Err(CliExitError::runtime(format!(
            "a host named {} already exists ({existing_ep}).\nRename it, or use: kore hosts edit {} --endpoint {new_ep}",
            go_quote(&existing.alias),
            existing.alias
        ))
        .into());
    }

    let mut entry = HostEntry {
        id: format!("host:{}", uuid::Uuid::new_v4()),
        alias: trimmed_label.clone(),
        url: clean_eps[0].clone(),
        endpoints: clean_eps,
        icon: icon.filter(|s| !s.trim().is_empty()),
        added_from: local_hostname(),
        updated_at: now_rfc3339(),
        token: token.unwrap_or_default(),
        node_ip: node_ip.unwrap_or_default(),
        default,
        ..Default::default()
    };
    entry.ensure_metadata(&local_hostname(), &now_rfc3339());
    cfg.add(entry)?;
    cfg.save_default()?;
    println!("Added {trimmed_label}.");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_hosts_edit(
    cfg: &mut HostsConfig,
    label: String,
    new_label: Option<String>,
    endpoints: Vec<String>,
    icon: Option<String>,
    token: Option<String>,
    node_ip: Option<String>,
) -> Result<()> {
    if new_label.is_none()
        && endpoints.is_empty()
        && icon.is_none()
        && token.is_none()
        && node_ip.is_none()
    {
        return Err(
            CliExitError::usage("give --label, --endpoint or --icon to say what to change").into(),
        );
    }

    let target = label.trim().to_string();
    if cfg.find(&target).is_none() {
        return Err(CliExitError::runtime(format!(
            "no host has that label: {}",
            go_quote(&target)
        ))
        .into());
    }

    if let Some(ref nl) = new_label {
        let nl_trimmed = nl.trim();
        if nl_trimmed.is_empty() {
            return Err(CliExitError::usage("host label must not be empty").into());
        }
        if nl_trimmed.chars().count() > 64 {
            return Err(CliExitError::usage("host label must be at most 64 characters").into());
        }
        if !nl_trimmed.eq_ignore_ascii_case(&target) && cfg.find(nl_trimmed).is_some() {
            return Err(CliExitError::runtime(format!(
                "a host named {} already exists",
                go_quote(nl_trimmed)
            ))
            .into());
        }
    }

    let final_label = {
        let entry = cfg.find_mut(&target).expect("validated host exists");
        if let Some(nl) = new_label {
            entry.alias = nl.trim().to_string();
        }
        if !endpoints.is_empty() {
            let clean_eps: Vec<String> = endpoints
                .into_iter()
                .map(|e| e.trim().trim_end_matches('/').to_string())
                .filter(|e| !e.is_empty())
                .collect();
            if clean_eps.is_empty() {
                return Err(CliExitError::usage("host endpoint must not be empty").into());
            }
            entry.url = clean_eps[0].clone();
            entry.endpoints = clean_eps;
        }
        if let Some(ic) = icon {
            if ic.trim().is_empty() {
                entry.icon = None;
            } else {
                entry.icon = Some(ic.trim().to_string());
            }
        }
        if let Some(tok) = token {
            entry.token = tok;
        }
        if let Some(nip) = node_ip {
            entry.node_ip = nip;
        }
        entry.updated_at = now_rfc3339();
        entry.alias.clone()
    };

    cfg.save_default()?;
    println!("Changed {final_label}.");
    Ok(())
}

pub fn cmd_hosts_remove(cfg: &mut HostsConfig, label: &str) -> Result<()> {
    let Some(removed) = cfg.remove(label) else {
        return Err(CliExitError::runtime(format!(
            "no host has that label: {}",
            go_quote(label)
        ))
        .into());
    };
    cfg.save_default()?;
    println!("Removed {removed}.");
    Ok(())
}

pub fn cmd_hosts_default(cfg: &mut HostsConfig, alias: &str) -> Result<()> {
    cfg.set_default(alias)?;
    cfg.save_default()?;
    println!("default host set to '{alias}'");
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct HostCheckResult {
    pub label: String,
    pub status: String,
    pub endpoint: String,
    pub detail: String,
}

async fn probe_host(entry: &HostEntry, timeout: Duration) -> HostCheckResult {
    let eps = entry.effective_endpoints();
    let mut last_status = "not reachable from here".to_string();
    let mut last_ep = entry.primary_endpoint();
    let mut last_detail = "no endpoints configured".to_string();

    for ep in eps {
        last_ep = ep.clone();
        let addr = if ep.contains("://") {
            ep.clone()
        } else if ep.starts_with('/') {
            format!("unix://{ep}")
        } else {
            format!("http://{ep}")
        };
        let Ok(client) = KoreClient::with_transport(
            addr,
            entry.token.clone(),
            if entry.node_ip.is_empty() {
                None
            } else {
                Some(entry.node_ip.clone())
            },
            None,
            entry.tls_fingerprint.as_deref(),
            timeout,
            false,
        ) else {
            last_status = "not reachable from here".into();
            last_detail = format!("invalid endpoint {ep}");
            continue;
        };
        match client.host_info().await {
            Ok(_) => {
                return HostCheckResult {
                    label: entry.alias.clone(),
                    status: "reachable".into(),
                    endpoint: ep,
                    detail: String::new(),
                };
            }
            Err(err) => {
                if err.downcast_ref::<HttpStatusError>().is_some() {
                    last_status = "down".into();
                } else {
                    last_status = "not reachable from here".into();
                }
                last_detail = err.to_string();
            }
        }
    }

    HostCheckResult {
        label: entry.alias.clone(),
        status: last_status,
        endpoint: last_ep,
        detail: last_detail,
    }
}

pub async fn cmd_hosts_check(
    cfg: &HostsConfig,
    labels: &[String],
    timeout: Duration,
    json_out: bool,
) -> Result<()> {
    let selected: Vec<HostEntry> = if labels.is_empty() {
        cfg.hosts.clone()
    } else {
        let mut out = Vec::with_capacity(labels.len());
        for lbl in labels {
            let Some(h) = cfg.find(lbl) else {
                return Err(CliExitError::runtime(format!(
                    "no host has that label: {}",
                    go_quote(lbl)
                ))
                .into());
            };
            out.push(h.clone());
        }
        out
    };

    if selected.is_empty() {
        if json_out {
            println!("{}", serde_json::to_string_pretty(&json!({ "hosts": [] }))?);
        } else {
            println!("No hosts. Add one with: kore hosts add LABEL ENDPOINT");
        }
        return Ok(());
    }

    let results = join_all(selected.iter().map(|h| probe_host(h, timeout))).await;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "hosts": results }))?
        );
        return Ok(());
    }

    let w_lbl = results
        .iter()
        .map(|r| r.label.len())
        .max()
        .unwrap_or(0)
        .max("LABEL".len());
    let w_st = results
        .iter()
        .map(|r| r.status.len())
        .max()
        .unwrap_or(0)
        .max("STATUS".len());
    let w_ep = results
        .iter()
        .map(|r| r.endpoint.len())
        .max()
        .unwrap_or(0)
        .max("ENDPOINT".len());
    println!(
        "{:<w_lbl$}  {:<w_st$}  {:<w_ep$}  DETAIL",
        "LABEL", "STATUS", "ENDPOINT"
    );
    for r in results {
        println!(
            "{:<w_lbl$}  {:<w_st$}  {:<w_ep$}  {}",
            r.label, r.status, r.endpoint, r.detail
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_list_json_redacts_tokens_and_matches_rex_schema() {
        let mut cfg = HostsConfig::default();
        cfg.hosts.push(HostEntry {
            id: "host:01900000-0000-7000-8000-000000000001".into(),
            alias: "devbox".into(),
            url: "http://127.0.0.1:8198".into(),
            endpoints: vec![
                "http://127.0.0.1:8198".into(),
                "https://devbox.example:7297".into(),
            ],
            icon: Some("server".into()),
            added_from: "laptop".into(),
            updated_at: "2026-10-03T12:00:00Z".into(),
            token: "SUPER_SECRET_BEARER_TOKEN_DO_NOT_LEAK".into(),
            node_ip: "10.0.0.1".into(),
            default: false,
            ..Default::default()
        });

        let out = build_hosts_list_output(&cfg);
        let serialized = serde_json::to_string_pretty(&out).unwrap();
        assert!(
            !serialized.contains("SUPER_SECRET_BEARER_TOKEN_DO_NOT_LEAK"),
            "SECURITY REGRESSION: bearer token leaked in hosts list --json: {serialized}"
        );
        assert!(
            !serialized.contains("\"token\""),
            "SECURITY REGRESSION: token field present in hosts list --json: {serialized}"
        );

        let val: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert!(val["home"]["this_machine"].is_boolean());
        assert!(val["home"]["endpoint"].is_string());
        assert!(val["warnings"].is_array());
        assert_eq!(val["hosts"][0]["host"]["label"], "devbox");
        assert_eq!(val["hosts"][0]["host"]["endpoints"][0], "http://127.0.0.1:8198");
        assert_eq!(val["hosts"][0]["host"]["endpoints"][1], "https://devbox.example:7297");
        assert_eq!(val["hosts"][0]["host"]["icon"], "server");
        assert_eq!(val["hosts"][0]["from"], "home");
        assert_eq!(val["hosts"][0]["held"], false);
    }

    #[test]
    fn hosts_list_empty_and_errors_match_rex_golden() {
        let empty = HostsConfig::default();
        assert_eq!(
            format_hosts_list_human(&empty),
            "No hosts. Add one with: kore hosts add LABEL ENDPOINT"
        );

        let mut cfg = HostsConfig::default();
        // Edit without flags -> exit 2 + exact Rex message
        let err_no_flags = cmd_hosts_edit(&mut cfg, "dev".into(), None, vec![], None, None, None)
            .unwrap_err();
        assert_eq!(crate::exit::classify_error(&err_no_flags), crate::exit::EXIT_USAGE);
        assert_eq!(
            err_no_flags.to_string(),
            "give --label, --endpoint or --icon to say what to change"
        );

        // Edit unknown host -> exit 1 + exact Rex message
        let err_nf = cmd_hosts_edit(
            &mut cfg,
            "zz-no-such-host".into(),
            Some("new".into()),
            vec![],
            None,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(crate::exit::classify_error(&err_nf), crate::exit::EXIT_RUNTIME);
        assert_eq!(
            err_nf.to_string(),
            r#"no host has that label: "zz-no-such-host""#
        );

        // Remove unknown host -> exit 1 + exact Rex message
        let err_rm = cmd_hosts_remove(&mut cfg, "zz-no-such-host").unwrap_err();
        assert_eq!(crate::exit::classify_error(&err_rm), crate::exit::EXIT_RUNTIME);
        assert_eq!(
            err_rm.to_string(),
            r#"no host has that label: "zz-no-such-host""#
        );
    }
}
