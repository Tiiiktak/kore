#![allow(dead_code)]
//! HTTP + local Unix Domain Socket (`unix://`) REST transport client for Kore v2 `/api/v2/*`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use kore_proto::endpoint::{KoreEndpointSpec, TlsPin};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use crate::ssh_tunnel::SshTunnelGuard;

const DEFAULT_REQ_TIMEOUT: Duration = Duration::from_secs(10);

/// Typed HTTP error preserving status code, optional machine-readable API
/// error code (e.g. `"ambiguous"`, `"not_found"`), and optional 2FA
/// confirmation challenge for high-blast-radius destructive operations.
#[derive(Debug)]
pub struct HttpStatusError {
    pub status: u16,
    pub method: String,
    pub path: String,
    pub message: String,
    pub code: Option<String>,
    pub confirmation: Option<kore_proto::object_model::ConfirmationChallenge>,
}

impl HttpStatusError {
    #[allow(dead_code)]
    pub fn new(
        status: u16,
        method: impl Into<String>,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::with_code(status, method, path, message, None)
    }

    pub fn with_code(
        status: u16,
        method: impl Into<String>,
        path: impl Into<String>,
        message: impl Into<String>,
        code: Option<String>,
    ) -> Self {
        Self {
            status,
            method: method.into(),
            path: path.into(),
            message: message.into(),
            code,
            confirmation: None,
        }
    }

    pub fn with_confirmation(
        mut self,
        confirmation: Option<kore_proto::object_model::ConfirmationChallenge>,
    ) -> Self {
        self.confirmation = confirmation;
        self
    }
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.code.is_some() {
            return f.write_str(&self.message);
        }
        write!(f, "HTTP {} {} {}: {}", self.status, self.method, self.path, self.message)
    }
}

impl std::error::Error for HttpStatusError {}

#[derive(Clone)]
pub struct KoreClient {
    pub base_url: String,
    pub token: String,
    pub default_node: Option<String>,
    pub client_target: Option<String>,
    pub timeout: Duration,
    pub autostart: bool,
    pub tls_pin: Option<TlsPin>,
    /// Pre-resolved relay WebSocket URL (`ws(s)://.../ws/client/<host_id>`) when
    /// constructed from a `relay://` or `relay+tls://` endpoint.
    pub relay_ws_url: Option<String>,
    http: reqwest::Client,
    _ssh_tunnel: Option<Arc<SshTunnelGuard>>,
}

impl KoreClient {
    #[allow(dead_code)]
    pub fn new(base_url: String, token: String, default_node: Option<String>) -> Result<Self> {
        Self::with_options(base_url, token, default_node, None, DEFAULT_REQ_TIMEOUT, true)
    }

    pub fn with_options(
        base_url: String,
        token: String,
        default_node: Option<String>,
        client_target: Option<String>,
        timeout: Duration,
        autostart: bool,
    ) -> Result<Self> {
        Self::with_transport(base_url, token, default_node, client_target, None, timeout, autostart)
    }

    pub fn with_transport(
        base_url: String,
        token: String,
        default_node: Option<String>,
        client_target: Option<String>,
        tls_fingerprint: Option<&str>,
        timeout: Duration,
        autostart: bool,
    ) -> Result<Self> {
        let mut effective_url = base_url.trim().trim_end_matches('/').to_string();
        let mut relay_ws_url: Option<String> = None;
        let mut ssh_tunnel: Option<Arc<SshTunnelGuard>> = None;
        let mut pin: Option<TlsPin> = match tls_fingerprint.map(str::trim).filter(|s| !s.is_empty()) {
            Some(fp) => Some(TlsPin::parse(fp).map_err(|e| {
                crate::exit::CliExitError::usage(format!("invalid TLS fingerprint: {e}"))
            })?),
            None => None,
        };

        if let Ok(spec) = KoreEndpointSpec::parse_or_host_port(&effective_url) {
            match spec {
                KoreEndpointSpec::Ssh(ssh_spec) => {
                    if pin.is_none() {
                        if let Some(ref fp) = ssh_spec.tls_fingerprint {
                            pin = Some(TlsPin::parse(fp).map_err(|e| {
                                crate::exit::CliExitError::usage(format!("invalid TLS fingerprint: {e}"))
                            })?);
                        }
                    }
                    let use_tls = pin.is_some() || ssh_spec.tls;
                    let guard = SshTunnelGuard::establish(&ssh_spec, use_tls, timeout)?;
                    effective_url = guard.local_base_url.clone();
                    ssh_tunnel = Some(Arc::new(guard));
                }
                KoreEndpointSpec::Http(http_spec) => {
                    effective_url = http_spec.base_url();
                    if pin.is_none() {
                        if let Some(ref fp) = http_spec.tls_fingerprint {
                            pin = Some(TlsPin::parse(fp).map_err(|e| {
                                crate::exit::CliExitError::usage(format!("invalid TLS fingerprint: {e}"))
                            })?);
                        }
                    }
                }
                KoreEndpointSpec::Unix { path } => {
                    effective_url = format!("unix://{path}");
                }
                KoreEndpointSpec::Mosh(_) => {
                    // `mosh://` is handled directly by `kore attach`; REST calls report an actionable error.
                }
                KoreEndpointSpec::Relay(relay_spec) => {
                    effective_url = relay_spec.rpc_base_url();
                    relay_ws_url = Some(relay_spec.ws_client_url());
                    if pin.is_none() {
                        if let Some(ref fp) = relay_spec.tls_fingerprint {
                            pin = Some(TlsPin::parse(fp).map_err(|e| {
                                crate::exit::CliExitError::usage(format!(
                                    "invalid TLS fingerprint: {e}"
                                ))
                            })?);
                        }
                    }
                }
            }
        }

        let http = crate::tls_client::build_http_client(timeout, pin)?;
        Ok(Self {
            base_url: effective_url,
            token,
            default_node: default_node.filter(|s| !s.trim().is_empty()),
            client_target: client_target.filter(|s| !s.trim().is_empty()),
            timeout,
            autostart,
            tls_pin: pin,
            relay_ws_url,
            http,
            _ssh_tunnel: ssh_tunnel,
        })
    }

    pub fn uds_path(&self) -> Option<&str> {
        self.base_url.strip_prefix("unix://")
    }

    pub fn effective_node<'a>(&'a self, node_ip: Option<&'a str>) -> Option<&'a str> {
        node_ip
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.default_node.as_deref())
    }

    /// Execute a raw JSON API call over either local UDS (`unix://`) or HTTP(S).
    pub async fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        self.api_with_confirm(method, path, body, None).await
    }

    /// Execute a JSON API call with an optional single-use `X-Kore-Confirm` 2FA token.
    pub async fn api_with_confirm(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        confirm_token: Option<&str>,
    ) -> Result<Value> {
        let norm_path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        if self.base_url.starts_with("mosh://") {
            return Err(crate::exit::CliExitError::usage(
                "mosh:// endpoints support interactive `kore attach`; use https://, http://, or ssh:// for REST commands",
            )
            .into());
        }
        let node_hdr = self.default_node.as_deref();
        let (status, bytes) = if let Some(sock) = self.uds_path() {
            uds_http_request(
                sock,
                method,
                &norm_path,
                "",
                node_hdr,
                confirm_token,
                body,
                self.timeout,
                self.autostart,
            )
            .await?
        } else {
            self.tcp_http_request(method, &norm_path, node_hdr, confirm_token, body)
                .await?
        };

        let parsed: Value = if bytes.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
            })
        };

        if status >= 400 {
            let msg = parsed["error"]["message"]
                .as_str()
                .or_else(|| parsed["error"].as_str())
                .or_else(|| parsed["raw"].as_str())
                .unwrap_or("request failed");
            let code = parsed["error"]["code"]
                .as_str()
                .or_else(|| parsed["code"].as_str())
                .map(String::from);
            let confirmation = parsed
                .get("error")
                .and_then(|e| e.get("confirmation"))
                .and_then(|c| serde_json::from_value(c.clone()).ok());
            return Err(HttpStatusError::with_code(status, method, norm_path, msg, code)
                .with_confirmation(confirmation)
                .into());
        }
        if parsed.get("ok") == Some(&Value::Bool(false)) {
            let msg = parsed["error"]["message"]
                .as_str()
                .or_else(|| parsed["error"].as_str())
                .unwrap_or("request returned ok=false");
            if let Some(code) = parsed["error"]["code"]
                .as_str()
                .or_else(|| parsed["code"].as_str())
                .map(String::from)
            {
                return Err(HttpStatusError::with_code(status, method, norm_path, msg, Some(code)).into());
            }
            return Err(anyhow!("{method} {norm_path}: {msg}"));
        }
        Ok(parsed)
    }

    async fn tcp_http_request(
        &self,
        method: &str,
        path: &str,
        node_hdr: Option<&str>,
        confirm_token: Option<&str>,
        body: Option<&Value>,
    ) -> Result<(u16, Vec<u8>)> {
        let m = reqwest::Method::from_bytes(method.to_ascii_uppercase().as_bytes())
            .with_context(|| format!("invalid HTTP method '{method}'"))?;
        let url = format!("{}{}", self.base_url, path);
        let mut rb = self.http.request(m, &url).timeout(self.timeout);
        if !self.token.is_empty() {
            rb = rb.bearer_auth(&self.token);
        }
        if let Some(n) = node_hdr.filter(|s| !s.is_empty()) {
            // Percent-encode `X-Kore-Node` so non-ASCII UTF-8 node labels (e.g. CJK)
            // remain valid pure-ASCII HTTP header values across reqwest/hyper/proxies.
            rb = rb.header("X-Kore-Node", pct_encode(n));
        }
        if let Some(tok) = confirm_token.filter(|s| !s.is_empty()) {
            rb = rb.header("X-Kore-Confirm", tok);
        }
        if let Some(b) = body {
            rb = rb.json(b);
        }
        let resp = rb.send().await.map_err(|e| {
            anyhow::Error::from(crate::exit::CliExitError::unreachable(format!(
                "connecting to Kore server {}: {e}",
                self.base_url
            )))
        })?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await?.to_vec();
        Ok((status, bytes))
    }

    // ---- Cluster & Host ----

    pub async fn call_method(&self, method: &str, body: Value) -> Result<Value> {
        let path = format!("/api/v2/call/{}", pct_encode(method));
        self.api("POST", &path, Some(&body)).await
    }

    pub async fn host_info(&self) -> Result<Value> {
        self.api("GET", "/api/v2/host", None).await
    }

    // ---- Blocks ----

    pub async fn list_blocks(&self, node_ip: Option<&str>) -> Result<Value> {
        let path = match self.effective_node(node_ip) {
            Some(n) => format!("/api/v2/blocks?node_ip={}", pct_encode(n)),
            None => "/api/v2/blocks".to_string(),
        };
        self.api("GET", &path, None).await
    }

    pub async fn get_block(&self, target: &str, node_ip: Option<&str>) -> Result<Value> {
        crate::exit::validate_target(target)?;
        let mut path = format!("/api/v2/blocks/{}", pct_encode(target));
        if let Some(n) = self.effective_node(node_ip) {
            path.push_str(&format!("?node_ip={}", pct_encode(n)));
        }
        self.api("GET", &path, None).await
    }

    pub async fn create_block(&self, mut body: Value, node_ip: Option<&str>) -> Result<Value> {
        if let Some(n) = self.effective_node(node_ip) {
            if let Some(obj) = body.as_object_mut() {
                obj.insert("node_ip".into(), json!(n));
            }
        }
        self.api("POST", "/api/v2/blocks", Some(&body)).await
    }

    pub async fn kill_block(&self, name: &str, node_ip: Option<&str>) -> Result<Value> {
        self.kill_block_opts(name, node_ip, false).await
    }

    pub async fn kill_block_opts(
        &self,
        name: &str,
        node_ip: Option<&str>,
        skip_undo: bool,
    ) -> Result<Value> {
        crate::exit::validate_target(name)?;
        let mut body = json!({ "name": name });
        if skip_undo {
            body["skip_undo"] = json!(true);
        }
        if let Some(n) = self.effective_node(node_ip) {
            body["node_ip"] = json!(n);
        }
        self.api("POST", "/api/v2/blocks/kill", Some(&body)).await
    }

    pub async fn wake_block(&self, name: &str, node_ip: Option<&str>) -> Result<Value> {
        crate::exit::validate_target(name)?;
        let mut body = json!({ "name": name });
        if let Some(n) = self.effective_node(node_ip) {
            body["node_ip"] = json!(n);
        }
        self.api("POST", "/api/v2/blocks/wake", Some(&body)).await
    }

    pub async fn send_input(
        &self,
        name: &str,
        node_ip: Option<&str>,
        mut payload: Value,
    ) -> Result<Value> {
        crate::exit::validate_target(name)?;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("name".into(), json!(name));
            if let Some(n) = self.effective_node(node_ip) {
                obj.insert("node_ip".into(), json!(n));
            }
        }
        self.api("POST", "/api/v2/blocks/input", Some(&payload)).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn capture(
        &self,
        name: &str,
        node_ip: Option<&str>,
        format: &str,
        trim: bool,
        unwrap: bool,
        lines: Option<usize>,
        screen: bool,
    ) -> Result<Value> {
        crate::exit::validate_target(name)?;
        let mut path = format!(
            "/api/v2/blocks/capture?name={}&format={}&trim={}&unwrap={}&screen={}",
            pct_encode(name),
            pct_encode(format),
            if trim { 1 } else { 0 },
            if unwrap { 1 } else { 0 },
            if screen { 1 } else { 0 },
        );
        if let Some(n) = lines {
            path.push_str(&format!("&lines={n}"));
        }
        if let Some(n) = self.effective_node(node_ip) {
            path.push_str("&node_ip=");
            path.push_str(&pct_encode(n));
        }
        self.api("GET", &path, None).await
    }

    // ---- Filesystem ----

    pub async fn fs_list(&self, remote_path: &str, node_ip: Option<&str>) -> Result<Value> {
        let mut path = format!("/api/v2/fs/list?path={}&hidden=1", pct_encode(remote_path));
        if let Some(n) = self.effective_node(node_ip) {
            path.push_str("&node_ip=");
            path.push_str(&pct_encode(n));
        }
        self.api("GET", &path, None).await
    }

    pub async fn fs_mkdir(&self, remote_path: &str, node_ip: Option<&str>) -> Result<Value> {
        let mut body = json!({ "path": remote_path });
        if let Some(n) = self.effective_node(node_ip) {
            body["node_ip"] = json!(n);
        }
        self.api("POST", "/api/v2/fs/mkdir", Some(&body)).await
    }

    pub async fn fs_readb(
        &self,
        remote_path: &str,
        offset: u64,
        len: usize,
        node_ip: Option<&str>,
    ) -> Result<Value> {
        let mut path = format!(
            "/api/v2/fs/readb?path={}&offset={}&len={}",
            pct_encode(remote_path),
            offset,
            len
        );
        if let Some(n) = self.effective_node(node_ip) {
            path.push_str("&node_ip=");
            path.push_str(&pct_encode(n));
        }
        self.api("GET", &path, None).await
    }

    pub async fn fs_upload(
        &self,
        remote_path: &str,
        data_b64: &str,
        offset: u64,
        append: bool,
        node_ip: Option<&str>,
    ) -> Result<Value> {
        let mut body = json!({
            "path": remote_path,
            "data_b64": data_b64,
            "offset": offset,
            "append": append,
        });
        if let Some(n) = self.effective_node(node_ip) {
            body["node_ip"] = json!(n);
        }
        self.api("POST", "/api/v2/fs/upload", Some(&body)).await
    }

    // ---- Tunnels & Broadcast ----

    pub async fn tunnels_list(&self, node_ip: Option<&str>) -> Result<Value> {
        let path = match self.effective_node(node_ip) {
            Some(n) => format!("/api/v2/tunnels?node_ip={}", pct_encode(n)),
            None => "/api/v2/tunnels".to_string(),
        };
        self.api("GET", &path, None).await
    }

    pub async fn tunnels_add(
        &self,
        listen_port: u16,
        target_host: &str,
        target_port: u16,
        node_ip: Option<&str>,
    ) -> Result<Value> {
        let mut body = json!({
            "action": "create",
            "listen_port": listen_port,
            "target_host": target_host,
            "target_port": target_port,
        });
        if let Some(n) = self.effective_node(node_ip) {
            body["node_ip"] = json!(n);
        }
        self.api("POST", "/api/v2/tunnels", Some(&body)).await
    }

    pub async fn tunnels_rm(&self, id: &str, node_ip: Option<&str>) -> Result<Value> {
        let mut body = json!({
            "action": "delete",
            "id": id,
        });
        if let Some(n) = self.effective_node(node_ip) {
            body["node_ip"] = json!(n);
        }
        self.api("POST", "/api/v2/tunnels", Some(&body)).await
    }

    pub async fn open_url(&self, client_id: &str, url: &str) -> Result<Value> {
        let body = json!({
            "client_id": client_id,
            "action": "app.open",
            "args": { "url": url },
            "origin": "api",
        });
        self.api("POST", "/api/v2/call/client.perform", Some(&body)).await
    }

    // ---- Authoritative Layout Tree ----

    pub async fn layout_tree(&self) -> Result<Value> {
        self.api("GET", "/api/v2/layout/tree", None).await
    }
}

/// Percent-encode a query parameter value per RFC 3986 unreserved set.
pub fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn reject_http_header_injection(field: &str, val: &str) -> Result<()> {
    if val.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(crate::exit::CliExitError::usage(format!(
            "invalid control character in HTTP {field}"
        ))
        .into());
    }
    Ok(())
}

/// Minimal HTTP/1.1 client over `tokio::net::UnixStream` (zero extra crates).
#[allow(clippy::too_many_arguments)]
async fn uds_http_request(
    sock_path: &str,
    method: &str,
    path: &str,
    token: &str,
    node_hdr: Option<&str>,
    confirm_token: Option<&str>,
    body: Option<&Value>,
    timeout: Duration,
    autostart: bool,
) -> Result<(u16, Vec<u8>)> {
    // Validate HTTP request-line tokens strictly (no CR/LF/NUL/spaces/tabs/control chars).
    if method.is_empty() || method.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(crate::exit::CliExitError::usage("invalid HTTP method").into());
    }
    if path.is_empty() || path.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(crate::exit::CliExitError::usage("invalid HTTP request path").into());
    }
    reject_http_header_injection("token", token)?;
    if let Some(n) = node_hdr {
        reject_http_header_injection("X-Kore-Node", n)?;
    }
    if let Some(c) = confirm_token {
        reject_http_header_injection("X-Kore-Confirm", c)?;
    }
    let payload = match body {
        Some(v) => serde_json::to_vec(v)?,
        None => Vec::new(),
    };
    let mut req = String::with_capacity(256 + payload.len());
    req.push_str(&format!(
        "{} {} HTTP/1.1\r\nHost: localhost\r\nAccept: application/json\r\nConnection: close\r\n",
        method.to_ascii_uppercase(),
        path
    ));
    if !token.is_empty() {
        req.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if let Some(n) = node_hdr.filter(|s| !s.is_empty()) {
        req.push_str(&format!("X-Kore-Node: {}\r\n", pct_encode(n)));
    }
    if let Some(c) = confirm_token.filter(|s| !s.is_empty()) {
        req.push_str(&format!("X-Kore-Confirm: {c}\r\n"));
    }
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    req.push_str("\r\n");

    let mut req_bytes = req.into_bytes();
    req_bytes.extend_from_slice(&payload);

    let raw = tokio::time::timeout(timeout, async {
        let mut stream = UnixStream::connect(sock_path).await.map_err(|e| {
            let msg = if e.kind() == std::io::ErrorKind::NotFound && !autostart {
                format!("no Kore server is running at {sock_path}, and autostart is disabled")
            } else {
                format!("connect UDS {sock_path}: {e}")
            };
            anyhow::Error::from(crate::exit::CliExitError::unreachable(msg))
        })?;
        #[cfg(unix)]
        {
            let expected_uid = unsafe { libc::geteuid() };
            let cred = stream.peer_cred().map_err(|e| {
                anyhow::Error::from(crate::exit::CliExitError::unreachable(format!(
                    "verify UDS peer credentials for {sock_path}: {e}"
                )))
            })?;
            if cred.uid() != expected_uid {
                return Err(crate::exit::CliExitError::unreachable(format!(
                    "refusing UDS {sock_path}: server uid {} does not match euid {expected_uid}",
                    cred.uid()
                ))
                .into());
            }
        }
        stream.write_all(&req_bytes).await?;
        stream.flush().await?;
        let mut buf = Vec::with_capacity(4096);
        stream.read_to_end(&mut buf).await?;
        Ok::<Vec<u8>, anyhow::Error>(buf)
    })
    .await
    .map_err(|_| crate::exit::CliExitError::unreachable(format!("UDS request timed out ({sock_path})")))??;

    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response over UDS (missing header terminator)"))?;
    let head = std::str::from_utf8(&raw[..sep]).context("invalid UTF-8 in HTTP response headers")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or_else(|| anyhow!("empty HTTP status line"))?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow!("missing HTTP status code in '{status_line}'"))?
        .parse()
        .context("invalid HTTP status code")?;

    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let body_slice = &raw[sep + 4..];
    let body = if is_chunked {
        decode_chunked(body_slice)?
    } else {
        body_slice.to_vec()
    };
    Ok((status, body))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&data[..pos])
            .context("invalid chunk size")?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .with_context(|| format!("bad chunk hex size '{size_str}'"))?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err(anyhow!("truncated HTTP chunk"));
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain_and_chunked_http_responses() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        let (st, body) = parse_http_response(plain).unwrap();
        assert_eq!(st, 200);
        assert_eq!(body, b"{\"ok\":true}");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (st2, body2) = parse_http_response(chunked).unwrap();
        assert_eq!(st2, 200);
        assert_eq!(body2, b"hello world");
    }

    #[test]
    fn pct_encode_handles_paths_and_spaces() {
        assert_eq!(pct_encode("/tmp/a b/c?d=1"), "%2Ftmp%2Fa%20b%2Fc%3Fd%3D1");
    }
}
