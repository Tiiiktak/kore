//! Multi-host configuration (`~/.config/kore/hosts.json`) and local UDS auto-discovery.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_FALLBACK_SERVER: &str = "http://127.0.0.1:8198";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    #[serde(default)]
    pub id: String,
    pub alias: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub added_from: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub node_ip: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default)]
    pub default: bool,
}

impl HostEntry {
    /// Effective ordered endpoints (prefers `endpoints`, falling back to legacy single `url`).
    pub fn effective_endpoints(&self) -> Vec<String> {
        if !self.endpoints.is_empty() {
            self.endpoints.clone()
        } else if !self.url.trim().is_empty() {
            vec![self.url.trim().trim_end_matches('/').to_string()]
        } else {
            Vec::new()
        }
    }

    pub fn primary_endpoint(&self) -> String {
        self.effective_endpoints()
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    /// Ensure Rex metadata fields (`id`, `endpoints`, `updated_at`) are populated.
    pub fn ensure_metadata(&mut self, added_from: &str, now_rfc3339: &str) {
        if self.id.trim().is_empty() {
            self.id = format!("host:{}", uuid::Uuid::new_v4());
        }
        if self.endpoints.is_empty() && !self.url.trim().is_empty() {
            self.endpoints = vec![self.url.trim().trim_end_matches('/').to_string()];
        } else if !self.endpoints.is_empty() {
            self.endpoints = self
                .endpoints
                .iter()
                .map(|e| e.trim().trim_end_matches('/').to_string())
                .filter(|e| !e.is_empty())
                .collect();
            if let Some(first) = self.endpoints.first() {
                self.url = first.clone();
            }
        }
        if self.added_from.trim().is_empty() {
            self.added_from = added_from.to_string();
        }
        if self.updated_at.trim().is_empty() {
            self.updated_at = now_rfc3339.to_string();
        }
        if self.icon.as_deref().is_some_and(|s| s.trim().is_empty()) {
            self.icon = None;
        }
    }
}

/// Sanitized Rex-schema host representation for CLI JSON output (`hosts list --json`).
/// Deliberately has NO `token` field so bearer credentials can NEVER leak into stdout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SanitizedHost {
    pub id: String,
    pub label: String,
    pub endpoints: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub added_from: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostsListEntry {
    pub host: SanitizedHost,
    pub from: String,
    pub held: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostsListHome {
    pub label: String,
    pub endpoint: String,
    pub this_machine: bool,
    pub reached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostsListOutput {
    pub home: HostsListHome,
    pub hosts: Vec<HostsListEntry>,
    pub warnings: Vec<String>,
}

impl HostEntry {
    pub fn to_sanitized(&self) -> SanitizedHost {
        let id = if self.id.trim().is_empty() {
            format!("host:{}", uuid::Uuid::new_v4())
        } else {
            self.id.clone()
        };
        SanitizedHost {
            id,
            label: self.alias.clone(),
            endpoints: self.effective_endpoints(),
            icon: self.icon.clone().filter(|s| !s.trim().is_empty()),
            added_from: if self.added_from.trim().is_empty() {
                "local".to_string()
            } else {
                self.added_from.clone()
            },
            updated_at: if self.updated_at.trim().is_empty() {
                "1970-01-01T00:00:00Z".to_string()
            } else {
                self.updated_at.clone()
            },
        }
    }
}

/// Redacted view of [`HostEntry`] for CLI display & `--json` output (NEVER prints plaintext tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostEntryPublic {
    pub alias: String,
    pub url: String,
    pub has_token: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub node_ip: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    pub default: bool,
}

impl From<&HostEntry> for HostEntryPublic {
    fn from(h: &HostEntry) -> Self {
        Self {
            alias: h.alias.clone(),
            url: h.url.clone(),
            has_token: !h.token.trim().is_empty(),
            node_ip: h.node_ip.clone(),
            tls_fingerprint: h.tls_fingerprint.clone(),
            endpoints: h.endpoints.clone(),
            host_id: h.host_id.clone(),
            transport: h.transport.clone(),
            default: h.default,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostsConfig {
    #[serde(default)]
    pub hosts: Vec<HostEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub server: String,
    pub token: String,
    pub node_ip: Option<String>,
    pub tls_fingerprint: Option<String>,
    pub source: String,
    /// True when `-S/--server` was explicitly passed (clears inherited local `KORE_BLOCK`).
    pub explicit_server: bool,
}

/// Return inherited `KORE_BLOCK` only when NOT explicitly overriding target server via `-S`.
pub fn effective_kore_block(explicit_server: bool) -> Option<String> {
    if explicit_server {
        return None;
    }
    std::env::var("KORE_BLOCK")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn hosts_config_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    hosts_config_path_in(Path::new(&home))
}

pub fn hosts_config_path_in(home: &Path) -> PathBuf {
    home.join(".config").join("kore").join("hosts.json")
}

impl HostsConfig {
    pub fn load_default() -> Self {
        Self::load_from(&hosts_config_path()).unwrap_or_default()
    }

    /// Fail-closed loader for mutating `hosts add/edit/rm/default` operations so
    /// a corrupt or transiently unreadable `hosts.json` is NEVER silently wiped.
    pub fn load_default_strict() -> Result<Self> {
        Self::load_from(&hosts_config_path())
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("read hosts config {}", path.display()))?;
        if raw.trim().is_empty() {
            return Ok(Self::default());
        }
        serde_json::from_str(&raw).with_context(|| format!("parse hosts config {}", path.display()))
    }

    pub fn save_default(&self) -> Result<()> {
        self.save_to(&hosts_config_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        let body = serde_json::to_string_pretty(self)? + "\n";
        kore_proto::fs_sec::atomic_write_private(path, body.as_bytes(), 0o600)
            .with_context(|| format!("atomically save hosts config {}", path.display()))?;
        Ok(())
    }

    pub fn find(&self, alias: &str) -> Option<&HostEntry> {
        self.hosts
            .iter()
            .find(|h| h.alias.eq_ignore_ascii_case(alias.trim()))
    }

    pub fn find_mut(&mut self, alias: &str) -> Option<&mut HostEntry> {
        let target = alias.trim();
        self.hosts
            .iter_mut()
            .find(|h| h.alias.eq_ignore_ascii_case(target))
    }

    pub fn default_host(&self) -> Option<&HostEntry> {
        self.hosts.iter().find(|h| h.default)
    }

    pub fn add(&mut self, mut entry: HostEntry) -> Result<()> {
        entry.alias = entry.alias.trim().to_string();
        entry.url = entry.url.trim().trim_end_matches('/').to_string();
        if entry.endpoints.is_empty() && !entry.url.is_empty() {
            entry.endpoints = vec![entry.url.clone()];
        } else if !entry.endpoints.is_empty() {
            entry.endpoints = entry
                .endpoints
                .iter()
                .map(|e| e.trim().trim_end_matches('/').to_string())
                .filter(|e| !e.is_empty())
                .collect();
            if let Some(first) = entry.endpoints.first() {
                entry.url = first.clone();
            }
        }
        if entry.alias.is_empty() {
            return Err(crate::exit::CliExitError::usage("host label must not be empty").into());
        }
        if entry.alias.chars().count() > 64 {
            return Err(
                crate::exit::CliExitError::usage("host label must be at most 64 characters").into(),
            );
        }
        if entry.url.is_empty() {
            return Err(crate::exit::CliExitError::usage("host endpoint must not be empty").into());
        }
        if entry.default {
            for h in &mut self.hosts {
                h.default = false;
            }
        }
        if let Some(existing) = self
            .hosts
            .iter_mut()
            .find(|h| h.alias.eq_ignore_ascii_case(&entry.alias))
        {
            *existing = entry;
        } else {
            self.hosts.push(entry);
        }
        Ok(())
    }

    pub fn remove(&mut self, alias: &str) -> Option<String> {
        let target = alias.trim();
        if let Some(pos) = self
            .hosts
            .iter()
            .position(|h| h.alias.eq_ignore_ascii_case(target))
        {
            let removed = self.hosts.remove(pos);
            Some(removed.alias)
        } else {
            None
        }
    }

    pub fn set_default(&mut self, alias: &str) -> Result<()> {
        let target = alias.trim();
        if !self.hosts.iter().any(|h| h.alias.eq_ignore_ascii_case(target)) {
            return Err(crate::exit::CliExitError::runtime(format!(
                "no host has that label: {}",
                crate::exit::go_quote(target)
            ))
            .into());
        }
        for h in &mut self.hosts {
            h.default = h.alias.eq_ignore_ascii_case(target);
        }
        Ok(())
    }
}

/// Default private per-user runtime directory:
/// `$KORE_RUNTIME_DIR` -> `$XDG_RUNTIME_DIR/kore` -> `/tmp/kore-v2-<euid>`.
///
/// Never defaults to `$HOME` when `XDG_RUNTIME_DIR` is unset, because `$HOME`
/// may reside on a shared network mount (NFS/GPFS) where Unix sockets, flocks,
/// and hot SQLite/checkpoint writes collide across hosts. `ensure_private_dir`
/// enforces strict `lstat` ownership + `0700` + non-symlink checks on `/tmp/kore-v2-<euid>`.
pub fn default_runtime_dir() -> PathBuf {
    if let Ok(rdir) = std::env::var("KORE_RUNTIME_DIR") {
        let trimmed = rdir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("kore");
        }
    }
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        PathBuf::from(format!("/tmp/kore-v2-{uid}"))
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("kore-v2")
    }
}

/// Candidate local Unix Domain Socket paths probed when no `-S` or `KORE_SERVER` is specified.
pub fn candidate_uds_paths() -> Vec<PathBuf> {
    // When `KORE_RUNTIME_DIR` is explicitly set (e.g. isolated test or dedicated
    // daemon instance), honor it strictly and NEVER fall through to global
    // `/tmp/kore-*` sockets belonging to another daemon!
    if let Ok(rdir) = std::env::var("KORE_RUNTIME_DIR") {
        let trimmed = rdir.trim();
        if !trimmed.is_empty() {
            return vec![PathBuf::from(trimmed).join("daemon.sock")];
        }
    }
    let mut out = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        if !xdg.trim().is_empty() {
            out.push(PathBuf::from(xdg.trim()).join("kore").join("daemon.sock"));
        }
    }
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        out.push(PathBuf::from(format!("/tmp/kore-{uid}/pty/daemon.sock")));
        out.push(PathBuf::from(format!("/tmp/kore-{uid}/daemon.sock")));
        out.push(PathBuf::from(format!("/tmp/kore-v2-{uid}/daemon.sock")));
    }
    out
}

/// Return the first live, connectable local daemon UDS path inside a verified
/// private `0700` directory, owned by the current EUID, and attested via peer cred.
pub fn discover_local_uds() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let my_uid = unsafe { libc::geteuid() };
        for p in candidate_uds_paths() {
            let Some(parent) = p.parent() else { continue };
            if kore_proto::fs_sec::verify_private_dir_lstat(parent).is_err() {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&p) else { continue };
            if meta.file_type().is_symlink() || meta.uid() != my_uid {
                continue;
            }
            let Ok(stream) = std::os::unix::net::UnixStream::connect(&p) else {
                continue;
            };
            if verify_std_unix_peer_uid(&stream, my_uid).is_ok() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(unix)]
fn verify_std_unix_peer_uid(stream: &std::os::unix::net::UnixStream, expected_uid: u32) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    use std::os::unix::io::AsRawFd;
    #[cfg(target_os = "linux")]
    {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if rc != 0 {
            return Err(std::io::Error::last_os_error());
        }
        if cred.uid != expected_uid {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("UDS peer uid {} != expected {}", cred.uid, expected_uid),
            ));
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (stream, expected_uid);
        Ok(())
    }
}

/// Normalize a `-S` / `KORE_SERVER` raw server selector when it is a server
/// address: a scheme (`http://`, `https://`, `unix://`), an absolute socket
/// path (`/path/to/daemon.sock`), or a bare `host:port` (matching Rex: "a value
/// with a port is always an address"). Returns `None` for bare labels that did
/// not match any `hosts.json` alias.
fn normalize_server_address(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.contains("://") {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with('/') {
        return Some(format!("unix://{trimmed}"));
    }
    if let Some((host_part, port_part)) = trimmed.rsplit_once(':') {
        if !host_part.is_empty()
            && !port_part.is_empty()
            && port_part.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(format!("http://{trimmed}"));
        }
    }
    None
}

fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|v| !v.is_empty()).map(String::from)
}

/// Probe the live local UDS daemon (fast 200ms blocking check) to see if a bare
/// `-S <label>` matches a currently joined Hub cluster peer (e.g. `-S 丹秘机`).
#[cfg(unix)]
fn probe_local_hub_peer(sock: &Path, query: &str) -> Option<String> {
    use std::io::{Read, Write};
    use std::time::Duration;
    let mut stream = std::os::unix::net::UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
    stream
        .write_all(b"GET /api/v2/peers HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .ok()?;
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..sep]).ok()?;
    if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&raw[sep + 4..]).ok()?;
    let peers = val.get("peers")?.as_array()?;
    let q = query.trim();
    for p in peers {
        let label = p.get("label").and_then(|v| v.as_str()).unwrap_or("");
        let nip = p.get("node_ip").and_then(|v| v.as_str()).unwrap_or("");
        let host = p.get("hostname").and_then(|v| v.as_str()).unwrap_or("");
        let hid = p.get("host_id").and_then(|v| v.as_str()).unwrap_or("");
        let nid = p.get("node_id").and_then(|v| v.as_str()).unwrap_or("");
        if label.eq_ignore_ascii_case(q)
            || nip.eq_ignore_ascii_case(q)
            || host.eq_ignore_ascii_case(q)
            || hid.eq_ignore_ascii_case(q)
            || nid.eq_ignore_ascii_case(q)
        {
            return Some(if !label.is_empty() {
                label.to_string()
            } else {
                nip.to_string()
            });
        }
    }
    None
}

#[cfg(not(unix))]
fn probe_local_hub_peer(_sock: &Path, _query: &str) -> Option<String> {
    None
}

/// Resolve server URL, auth token, and optional `node_ip` following precedence:
/// `-S <alias|peer|address>` -> `KORE_SERVER` env -> local UDS -> `hosts.json` default -> local default fallback.
pub fn resolve_target(
    explicit_server: Option<&str>,
    explicit_token: Option<&str>,
    explicit_node: Option<&str>,
    cfg: &HostsConfig,
) -> Result<ResolvedTarget> {
    let env_server = std::env::var("KORE_SERVER").ok();
    let local_uds = discover_local_uds();
    // If `-S <bare-label>` misses hosts.json, check if it names a live joined Hub peer!
    if let Some(raw) = non_empty(explicit_server) {
        if cfg.find(&raw).is_none() && normalize_server_address(&raw).is_none() {
            if let Some(ref sock) = local_uds {
                if let Some(peer_label) = probe_local_hub_peer(sock, &raw) {
                    return Ok(ResolvedTarget {
                        server: format!("unix://{}", sock.display()),
                        token: String::new(),
                        node_ip: non_empty(explicit_node).or(Some(peer_label)),
                        tls_fingerprint: None,
                        source: format!("hub-peer:{raw}"),
                        explicit_server: true,
                    });
                }
            }
        }
    }
    let env_token = std::env::var("KORE_TOKEN").ok();
    resolve_target_with_env_token(
        explicit_server,
        env_server.as_deref(),
        explicit_token,
        env_token.as_deref(),
        explicit_node,
        local_uds.as_deref(),
        cfg,
    )
}

#[cfg(test)]
pub fn resolve_target_with(
    explicit_server: Option<&str>,
    env_server: Option<&str>,
    explicit_token: Option<&str>,
    explicit_node: Option<&str>,
    local_uds: Option<&Path>,
    cfg: &HostsConfig,
) -> Result<ResolvedTarget> {
    resolve_target_with_env_token(
        explicit_server,
        env_server,
        explicit_token,
        None,
        explicit_node,
        local_uds,
        cfg,
    )
}

fn resolve_target_with_env_token(
    explicit_server: Option<&str>,
    env_server: Option<&str>,
    explicit_token: Option<&str>,
    env_token: Option<&str>,
    explicit_node: Option<&str>,
    local_uds: Option<&Path>,
    cfg: &HostsConfig,
) -> Result<ResolvedTarget> {
    let cli_tok = non_empty(explicit_token);
    let amb_tok = non_empty(env_token);
    let node_override = non_empty(explicit_node);

    let resolve_entry = |entry: &HostEntry, source: String, explicit: bool| {
        // Explicit `-T/--token` overrides `entry.token`, while ambient `KORE_TOKEN`
        // NEVER clobbers a host's stored `entry.token`.
        let effective_tok = if let Some(t) = cli_tok.clone() {
            t
        } else if !entry.token.is_empty() {
            entry.token.clone()
        } else {
            amb_tok.clone().unwrap_or_default()
        };
        ResolvedTarget {
            server: entry.primary_endpoint(),
            token: effective_tok,
            node_ip: node_override.clone().or_else(|| non_empty(Some(&entry.node_ip))),
            tls_fingerprint: entry.tls_fingerprint.clone(),
            source,
            explicit_server: explicit,
        }
    };
    let tok_override = cli_tok.clone().or_else(|| amb_tok.clone());

    if let Some(raw) = non_empty(explicit_server) {
        if let Some(entry) = cfg.find(&raw) {
            return Ok(resolve_entry(entry, format!("alias:{}", entry.alias), true));
        }
        // Rex parity (P1-12): an unknown bare `-S` value is treated as a host address
        // (probing https://<host>) so dial/DNS failure exits 4 (unreachable), NOT 1.
        let addr = normalize_server_address(&raw).unwrap_or_else(|| format!("https://{raw}"));
        let embedded_fp = kore_proto::endpoint::KoreEndpointSpec::parse_or_host_port(&addr)
            .ok()
            .and_then(|s| s.tls_fingerprint().map(String::from));
        let token = if addr.starts_with("unix://") {
            String::new()
        } else {
            tok_override.unwrap_or_default()
        };
        return Ok(ResolvedTarget {
            server: addr,
            token,
            node_ip: node_override,
            tls_fingerprint: embedded_fp,
            source: "flag:-S".into(),
            explicit_server: true,
        });
    }

    if let Some(raw) = non_empty(env_server) {
        if let Some(entry) = cfg.find(&raw) {
            return Ok(resolve_entry(entry, format!("env:alias:{}", entry.alias), false));
        }
        let addr = normalize_server_address(&raw).unwrap_or_else(|| format!("https://{raw}"));
        let embedded_fp = kore_proto::endpoint::KoreEndpointSpec::parse_or_host_port(&addr)
            .ok()
            .and_then(|s| s.tls_fingerprint().map(String::from));
        let token = if addr.starts_with("unix://") {
            String::new()
        } else {
            tok_override.unwrap_or_default()
        };
        return Ok(ResolvedTarget {
            server: addr,
            token,
            node_ip: node_override,
            tls_fingerprint: embedded_fp,
            source: "env:KORE_SERVER".into(),
            explicit_server: false,
        });
    }

    if let Some(sock) = local_uds {
        return Ok(ResolvedTarget {
            server: format!("unix://{}", sock.display()),
            token: String::new(),
            node_ip: node_override,
            tls_fingerprint: None,
            source: "uds:auto".into(),
            explicit_server: false,
        });
    }

    if let Some(entry) = cfg.default_host() {
        return Ok(resolve_entry(entry, format!("default:{}", entry.alias), false));
    }

    Ok(ResolvedTarget {
        server: DEFAULT_FALLBACK_SERVER.into(),
        token: tok_override.unwrap_or_default(),
        node_ip: node_override,
        tls_fingerprint: None,
        source: "fallback".into(),
        explicit_server: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_hosts_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kore-cli-hosts-test-{}-{}-{}",
            tag,
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        hosts_config_path_in(&dir)
    }

    #[test]
    fn hosts_json_roundtrip_and_default_switch() {
        let path = temp_hosts_path("roundtrip");
        let mut cfg = HostsConfig::default();
        cfg.add(HostEntry {
            id: String::new(),
            alias: "dev".into(),
            url: "http://10.0.0.1:8198/".into(),
            icon: None,
            added_from: String::new(),
            updated_at: String::new(),
            token: "tok-dev".into(),
            node_ip: "10.0.0.1".into(),
            tls_fingerprint: None,
            endpoints: vec![],
            host_id: None,
            transport: None,
            default: true,
        })
        .unwrap();
        cfg.add(HostEntry {
            id: String::new(),
            alias: "gpu".into(),
            url: "https://gpu.example.com".into(),
            icon: None,
            added_from: String::new(),
            updated_at: String::new(),
            token: "tok-gpu".into(),
            node_ip: "10.0.0.2".into(),
            tls_fingerprint: Some(format!("sha256:{}", "ab".repeat(32))),
            endpoints: vec!["https://gpu.example.com".into()],
            host_id: Some("gpu-1".into()),
            transport: Some("https".into()),
            default: true,
        })
        .unwrap();

        // Redacted public view NEVER contains plaintext tokens.
        let pub_json = serde_json::to_string(&HostEntryPublic::from(cfg.find("gpu").unwrap())).unwrap();
        assert!(!pub_json.contains("tok-gpu"));
        assert!(pub_json.contains("\"has_token\":true"));

        assert!(!cfg.find("dev").unwrap().default);
        assert!(cfg.find("GPU").unwrap().default);
        assert_eq!(cfg.find("dev").unwrap().url, "http://10.0.0.1:8198");

        cfg.save_to(&path).unwrap();
        let loaded = HostsConfig::load_from(&path).unwrap();
        assert_eq!(loaded, cfg);

        let mut updated = loaded;
        updated.set_default("dev").unwrap();
        assert_eq!(updated.default_host().unwrap().alias, "dev");
        assert_eq!(updated.remove("GPU").as_deref(), Some("gpu"));
        assert!(updated.remove("missing").is_none());
        updated.save_to(&path).unwrap();

        let reloaded = HostsConfig::load_from(&path).unwrap();
        assert_eq!(reloaded.hosts.len(), 1);
        assert_eq!(reloaded.hosts[0].alias, "dev");

        // P0-9 SECURITY: sanitized host JSON MUST NEVER contain bearer tokens.
        let sanitized_json = serde_json::to_string(&reloaded.hosts[0].to_sanitized()).unwrap();
        assert!(!sanitized_json.contains("tok-dev"), "bearer token leaked: {sanitized_json}");
        assert!(!sanitized_json.contains("\"token\""), "token key present: {sanitized_json}");

        let _ = fs::remove_dir_all(path.parent().unwrap().parent().unwrap().parent().unwrap());
    }

    #[test]
    fn resolve_target_precedence_and_alias_lookup() {
        let mut cfg = HostsConfig::default();
        cfg.add(HostEntry {
            id: String::new(),
            alias: "prod".into(),
            url: "http://10.1.2.3:8198".into(),
            icon: None,
            added_from: String::new(),
            updated_at: String::new(),
            token: "secret-prod".into(),
            node_ip: "10.1.2.3".into(),
            tls_fingerprint: None,
            endpoints: vec![],
            host_id: None,
            transport: None,
            default: true,
        })
        .unwrap();

        // 1. Explicit alias resolves url + token + node_ip (case-insensitive)
        let r = resolve_target_with(Some("PROD"), None, None, None, None, &cfg).unwrap();
        assert_eq!(r.server, "http://10.1.2.3:8198");
        assert_eq!(r.token, "secret-prod");
        assert_eq!(r.node_ip.as_deref(), Some("10.1.2.3"));

        // 2. Explicit token & node override alias defaults
        let r2 = resolve_target_with(Some("prod"), None, Some("override-tok"), Some("10.9.9.9"), None, &cfg).unwrap();
        assert_eq!(r2.token, "override-tok");
        assert_eq!(r2.node_ip.as_deref(), Some("10.9.9.9"));

        // 3. KORE_SERVER beats UDS and hosts.json default
        let uds = PathBuf::from("/tmp/kore-v2-live/daemon.sock");
        let r3 = resolve_target_with(None, Some("http://127.0.0.1:9000"), None, None, Some(&uds), &cfg).unwrap();
        assert_eq!(r3.server, "http://127.0.0.1:9000");

        // 4. Local UDS beats hosts.json default
        let r4 = resolve_target_with(None, None, None, None, Some(&uds), &cfg).unwrap();
        assert_eq!(r4.server, "unix:///tmp/kore-v2-live/daemon.sock");
        assert_eq!(r4.source, "uds:auto");

        // 5. Default host beats fallback
        let r5 = resolve_target_with(None, None, None, None, None, &cfg).unwrap();
        assert_eq!(r5.server, "http://10.1.2.3:8198");
        assert_eq!(r5.source, "default:prod");

        // 6. Empty config + no UDS falls back to local default
        let empty = HostsConfig::default();
        let r6 = resolve_target_with(None, None, None, None, None, &empty).unwrap();
        assert_eq!(r6.server, DEFAULT_FALLBACK_SERVER);
        assert_eq!(r6.source, "fallback");

        // 7. Bare host:port is always treated as an address (matching Rex -S)
        let r7 = resolve_target_with(Some("127.0.0.1:8298"), None, None, None, None, &empty).unwrap();
        assert_eq!(r7.server, "http://127.0.0.1:8298");

        // 8. P1-12: Unknown bare `-S` label is treated as an address (`https://<label>`)
        //    so connecting/probing fails with unreachable (exit 4), matching Rex 1.0.1.
        let r8 = resolve_target_with(Some("zz-no-such-host"), None, None, None, None, &empty)
            .unwrap();
        assert_eq!(r8.server, "https://zz-no-such-host");
        assert_eq!(r8.source, "flag:-S");
        assert!(r8.explicit_server);
    }
}
