//! Per-flavor panel driver abstraction.
//!
//! Centralizes panel kind resolution, `panel_config` validation, and server-side
//! verification for the polymorphic panel flavors (`terminal`, `file`, `browser`,
//! and extensible `custom` panels such as `kore.panel.*` / `custom:*`).
//!
//! `PanelKind::resolve` intentionally delegates to [`crate::object_ops::validate_flavor`]
//! so flavor aliases and canonical names stay consistent with block creation; any
//! unrecognized (or non-panel, e.g. tunnel) flavor falls back to [`PanelKind::Custom`].

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use kore_proto::model::BlockStatus;
use kore_proto::object_model::{
    validate_panel_config, BlockEntity, BROWSER_CREATOR, FILE_CREATOR, PANEL_CREATOR,
    TERMINAL_CREATOR,
};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::api::state::{is_blocked_wview_ip, validate_wview_target_url};

const VERIFY_MAX_BODY_BYTES: usize = 512 * 1024;
const VERIFY_TIMEOUT: Duration = Duration::from_secs(10);

/// Polymorphic panel flavor classes handled by the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelKind {
    Terminal,
    File,
    Browser,
    Custom,
}

impl PanelKind {
    pub fn resolve(flavor: &str) -> Self {
        resolve(flavor)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PanelKind::Terminal => "terminal",
            PanelKind::File => "file",
            PanelKind::Browser => "browser",
            PanelKind::Custom => "custom",
        }
    }

    pub fn driver(self) -> &'static dyn PanelDriver {
        driver_for(self)
    }

    pub fn validate_config(self, panel_config: Option<&Value>) -> Result<(), String> {
        validate_config(self, panel_config)
    }
}

/// Resolve a block flavor (short, `kore.*`, Rex terminal alias, or custom name)
/// into its [`PanelKind`]. Unknown flavors fall back to [`PanelKind::Custom`].
pub fn resolve(flavor: &str) -> PanelKind {
    match crate::object_ops::validate_flavor(flavor) {
        Ok((creator, _, _)) => match creator.as_str() {
            TERMINAL_CREATOR => PanelKind::Terminal,
            FILE_CREATOR => PanelKind::File,
            BROWSER_CREATOR => PanelKind::Browser,
            PANEL_CREATOR => PanelKind::Custom,
            // Non-panel virtual blocks (e.g. `kore.tunnel.*`) share the extensible
            // custom-panel verification path.
            _ => PanelKind::Custom,
        },
        Err(_) => PanelKind::Custom,
    }
}

/// Validate a panel's `panel_config` for its flavor.
///
/// Today every flavor shares the wire-level contract from
/// [`kore_proto::object_model::validate_panel_config`] (JSON object or null,
/// bounded to [`kore_proto::object_model::PANEL_CONFIG_MAX_BYTES`]).
/// Flavor-specific checks belong here, dispatched on `kind`, without tightening
/// what existing clients already rely on.
pub fn validate_config(kind: PanelKind, panel_config: Option<&Value>) -> Result<(), String> {
    let _ = kind;
    validate_panel_config(panel_config).map(|_| ())
}

/// Server-side verification report for one panel.
///
/// Serializes to the exact JSON object exposed under `verify` in
/// `POST /api/v2/blocks/:id/verify` responses.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PanelVerifyReport {
    pub verified: bool,
    pub source: &'static str,
    /// Present only for terminal reports (matching the historical response shape).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flavor: Option<String>,
    pub panel_kind: &'static str,
    pub diagnostics: Value,
    /// Always serialized (as `null` on success) so clients can read `.verify.hint`.
    pub hint: Option<String>,
}

impl PanelVerifyReport {
    pub fn to_json_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }

    pub fn hint_value(&self) -> Value {
        self.hint.clone().map(Value::String).unwrap_or(Value::Null)
    }
}

type PanelFuture<'a> = Pin<Box<dyn Future<Output = PanelVerifyReport> + Send + 'a>>;

/// Per-flavor panel behavior.
pub trait PanelDriver: Send + Sync {
    fn kind(&self) -> PanelKind;

    fn validate_config(&self, panel_config: Option<&Value>) -> Result<(), String> {
        validate_config(self.kind(), panel_config)
    }

    fn verify<'a>(
        &'a self,
        block: &'a BlockEntity,
        live_status: Option<BlockStatus>,
        telemetry: Option<&'a Value>,
    ) -> PanelFuture<'a>;
}

/// Verify a panel block using its flavor's driver.
///
/// `live_status` is the fresh daemon-side PTY status when the caller has one;
/// drivers that do not manage PTYs ignore it. When absent, the terminal driver
/// derives run state from the block's persisted `last_exit`.
pub async fn verify(block: &BlockEntity, telemetry: Option<&Value>) -> PanelVerifyReport {
    verify_with_status(block, None, telemetry).await
}

pub(crate) async fn verify_with_status(
    block: &BlockEntity,
    live_status: Option<BlockStatus>,
    telemetry: Option<&Value>,
) -> PanelVerifyReport {
    driver_for(resolve(&block.flavor))
        .verify(block, live_status, telemetry)
        .await
}

/// Report returned when a block target resolved but vanished before probing.
pub fn unknown_block_report() -> PanelVerifyReport {
    PanelVerifyReport {
        verified: false,
        source: "daemon-state",
        flavor: None,
        panel_kind: "unknown",
        diagnostics: json!({ "error": "block not found" }),
        hint: Some("verify the block target id".to_string()),
    }
}

fn driver_for(kind: PanelKind) -> &'static dyn PanelDriver {
    static TERMINAL: TerminalDriver = TerminalDriver;
    static FILE: FileDriver = FileDriver;
    static BROWSER: BrowserDriver = BrowserDriver;
    static CUSTOM: CustomDriver = CustomDriver;
    match kind {
        PanelKind::Terminal => &TERMINAL,
        PanelKind::File => &FILE,
        PanelKind::Browser => &BROWSER,
        PanelKind::Custom => &CUSTOM,
    }
}

fn panel_config_str<'a>(block: &'a BlockEntity, key: &str) -> Option<&'a str> {
    block
        .panel_config
        .as_ref()
        .and_then(|c| c.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn block_status_str(status: BlockStatus) -> &'static str {
    match status {
        BlockStatus::Running => "running",
        BlockStatus::Dormant => "dormant",
        BlockStatus::Exited => "exited",
    }
}

struct TerminalDriver;

impl PanelDriver for TerminalDriver {
    fn kind(&self) -> PanelKind {
        PanelKind::Terminal
    }

    fn verify<'a>(
        &'a self,
        block: &'a BlockEntity,
        live_status: Option<BlockStatus>,
        _telemetry: Option<&'a Value>,
    ) -> PanelFuture<'a> {
        let status = live_status.unwrap_or_else(|| {
            if block.last_exit.is_some() {
                BlockStatus::Exited
            } else {
                BlockStatus::Running
            }
        });
        let running = status == BlockStatus::Running;
        // Preserve the historical `flavor` field source: `panel_config.flavor`
        // (defaulting to an empty string when unset).
        let flavor = block
            .panel_config
            .as_ref()
            .and_then(|c| c.get("flavor"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let report = PanelVerifyReport {
            verified: running,
            source: "daemon-state",
            flavor: Some(flavor),
            panel_kind: PanelKind::Terminal.as_str(),
            diagnostics: json!({ "status": block_status_str(status) }),
            hint: if running {
                None
            } else {
                Some("terminal block is not running; wake or reopen it".to_string())
            },
        };
        Box::pin(std::future::ready(report))
    }
}

struct FileDriver;

impl PanelDriver for FileDriver {
    fn kind(&self) -> PanelKind {
        PanelKind::File
    }

    fn verify<'a>(
        &'a self,
        block: &'a BlockEntity,
        _live_status: Option<BlockStatus>,
        _telemetry: Option<&'a Value>,
    ) -> PanelFuture<'a> {
        let path = panel_config_str(block, "path").unwrap_or("");
        Box::pin(std::future::ready(probe_file(path)))
    }
}

struct BrowserDriver;

impl PanelDriver for BrowserDriver {
    fn kind(&self) -> PanelKind {
        PanelKind::Browser
    }

    fn verify<'a>(
        &'a self,
        block: &'a BlockEntity,
        _live_status: Option<BlockStatus>,
        telemetry: Option<&'a Value>,
    ) -> PanelFuture<'a> {
        let url = panel_config_str(block, "url").unwrap_or("");
        Box::pin(async move { probe_browser(url, telemetry).await })
    }
}

struct CustomDriver;

impl PanelDriver for CustomDriver {
    fn kind(&self) -> PanelKind {
        PanelKind::Custom
    }

    fn verify<'a>(
        &'a self,
        block: &'a BlockEntity,
        _live_status: Option<BlockStatus>,
        _telemetry: Option<&'a Value>,
    ) -> PanelFuture<'a> {
        // Custom panels are client-rendered; the daemon verifies that the block is
        // still registered in the authoritative object model.
        let report = PanelVerifyReport {
            verified: true,
            source: "daemon-state",
            flavor: Some(block.flavor.clone()),
            panel_kind: PanelKind::Custom.as_str(),
            diagnostics: json!({ "flavor": block.flavor }),
            hint: None,
        };
        Box::pin(std::future::ready(report))
    }
}

fn probe_file(path: &str) -> PanelVerifyReport {
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        match std::env::var("HOME") {
            Ok(h) => format!("{}/{}", h.trim_end_matches('/'), rest),
            Err(_) => path.to_string(),
        }
    } else {
        path.to_string()
    };
    match std::fs::metadata(&expanded) {
        Ok(meta) => {
            let is_dir = meta.is_dir();
            let non_empty = if is_dir {
                std::fs::read_dir(&expanded)
                    .map(|mut it| it.next().is_some())
                    .unwrap_or(false)
            } else {
                meta.len() > 0
            };
            let verified = is_dir || meta.len() > 0;
            PanelVerifyReport {
                verified,
                source: "server-probe",
                flavor: None,
                panel_kind: PanelKind::File.as_str(),
                diagnostics: json!({
                    "path": expanded,
                    "exists": true,
                    "is_dir": is_dir,
                    "size_bytes": meta.len(),
                    "non_empty": non_empty,
                }),
                hint: if verified {
                    None
                } else {
                    Some("file is empty; nothing to preview".to_string())
                },
            }
        }
        Err(e) => PanelVerifyReport {
            verified: false,
            source: "server-probe",
            flavor: None,
            panel_kind: PanelKind::File.as_str(),
            diagnostics: json!({ "path": expanded, "exists": false, "error": e.to_string() }),
            hint: Some("check that the path exists on this node".to_string()),
        },
    }
}

fn browser_failure(url: &str, error: impl Into<Value>, hint: &str) -> PanelVerifyReport {
    PanelVerifyReport {
        verified: false,
        source: "server-probe",
        flavor: None,
        panel_kind: PanelKind::Browser.as_str(),
        diagnostics: json!({ "url": url, "error": error.into() }),
        hint: Some(hint.to_string()),
    }
}

async fn probe_browser(url: &str, telemetry: Option<&Value>) -> PanelVerifyReport {
    let parsed = match validate_wview_target_url(url) {
        Ok(u) => u,
        Err(msg) => {
            return browser_failure(
                url,
                msg,
                "use an http(s) URL without embedded credentials",
            );
        }
    };
    let host_str = parsed
        .host_str()
        .unwrap_or("")
        .trim_matches(|c| c == '[' || c == ']')
        .to_string();
    let port = parsed.port_or_known_default().unwrap_or(80);
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(VERIFY_TIMEOUT);
    if host_str.parse::<std::net::IpAddr>().is_err() {
        match tokio::net::lookup_host((host_str.as_str(), port)).await {
            Ok(iter) => {
                let addrs: Vec<std::net::SocketAddr> = iter.collect();
                if addrs.is_empty() {
                    return browser_failure(
                        url,
                        "DNS resolved to no addresses",
                        "verify the hostname resolves on this node",
                    );
                }
                if addrs.iter().any(|sa| is_blocked_wview_ip(sa.ip())) {
                    return browser_failure(
                        url,
                        "resolved to a blocked IP",
                        "metadata/link-local targets are not allowed",
                    );
                }
                builder = builder.resolve_to_addrs(&host_str, &addrs);
            }
            Err(e) => {
                return browser_failure(
                    url,
                    format!("DNS resolution failed: {e}"),
                    "verify the hostname resolves on this node",
                );
            }
        }
    }
    let client = match builder.build() {
        Ok(c) => c,
        Err(e) => {
            return browser_failure(url, e.to_string(), "internal probe client error");
        }
    };
    let resp = match client.get(parsed).send().await {
        Ok(r) => r,
        Err(e) => {
            return browser_failure(
                url,
                e.to_string(),
                "check that the upstream service is running and reachable",
            );
        }
    };
    let status = resp.status();
    let final_url = resp.url().to_string();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut body = Vec::new();
    if let Ok(chunk) = resp.bytes().await {
        let take = chunk.len().min(VERIFY_MAX_BODY_BYTES);
        body.extend_from_slice(&chunk[..take]);
    }
    let body_non_empty = body.iter().any(|b| !b.is_ascii_whitespace());
    let looks_html = content_type.to_ascii_lowercase().contains("html");
    let http_ok = status.is_success();
    let body_ok = if looks_html {
        // An HTML document with an empty <body> is a blank page: fail verify.
        let s = String::from_utf8_lossy(&body);
        let lower = s.to_ascii_lowercase();
        if lower.contains("<body") {
            body_non_empty
                && !lower.contains("<body></body>")
                && !lower.contains("<body>\n</body>")
        } else {
            body_non_empty
        }
    } else {
        body_non_empty
    };
    // Merge client-reported fatal signals when a browser client is connected.
    let (client_console_errors, client_page_errors, client_failed) = telemetry
        .and_then(Value::as_object)
        .map(|o| {
            (
                o.get("console_errors")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                o.get("page_errors")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                o.get("failed_requests")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    let client_has_errors = !client_page_errors.is_empty()
        || !client_console_errors.is_empty()
        || !client_failed.is_empty();
    let verified = http_ok && body_ok && !client_has_errors;
    let mut diag = Map::new();
    diag.insert("url".into(), json!(url));
    diag.insert("final_url".into(), json!(final_url));
    diag.insert("http_status".into(), json!(status.as_u16()));
    diag.insert("content_type".into(), json!(content_type));
    diag.insert("body_bytes".into(), json!(body.len()));
    diag.insert("body_non_empty".into(), json!(body_non_empty));
    if let Some(t) = telemetry {
        diag.insert("client_telemetry".into(), t.clone());
    }
    let hint = if !http_ok {
        Some("upstream returned a non-2xx HTTP status; check the server route".to_string())
    } else if !body_ok {
        Some(
            "page responded but rendered no content (blank DOM); check the app's static assets and JS"
                .to_string(),
        )
    } else if !client_console_errors.is_empty()
        || !client_page_errors.is_empty()
        || !client_failed.is_empty()
    {
        Some(
            "browser client reported console/page/request errors; open the panel to inspect"
                .to_string(),
        )
    } else {
        None
    };
    PanelVerifyReport {
        verified,
        source: "server-probe",
        flavor: None,
        panel_kind: PanelKind::Browser.as_str(),
        diagnostics: Value::Object(diag),
        hint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::object_model::{BlockId, HostId, LastExit, SessionId};

    fn test_block(flavor: &str, panel_config: Option<Value>) -> BlockEntity {
        BlockEntity {
            block_id: BlockId::new("block:00000000-0000-0000-0000-000000000001"),
            session_id: SessionId::new("session:00000000-0000-0000-0000-000000000001"),
            label: "panel".to_string(),
            creator_name: String::new(),
            flavor: flavor.to_string(),
            host_id: HostId("host-1".to_string()),
            node_id: None,
            legacy_node_ip: None,
            options: None,
            panel_config,
            created_at_ms: 0,
            last_exit: None,
        }
    }

    #[test]
    fn resolve_handles_short_kore_and_alias_names() {
        for flavor in ["terminal", "shell", "kore.terminal.shell", "com.superlogical.terminal.shell"] {
            assert_eq!(resolve(flavor), PanelKind::Terminal, "flavor {flavor:?}");
        }
        for flavor in ["file", "files", "kore.file", "kore.file.browser"] {
            assert_eq!(resolve(flavor), PanelKind::File, "flavor {flavor:?}");
        }
        for flavor in ["browser", "web", "kore.browser", "kore.browser.view"] {
            assert_eq!(resolve(flavor), PanelKind::Browser, "flavor {flavor:?}");
        }
        for flavor in ["kore.panel.diff", "kore.panel.metrics", "custom:diff"] {
            assert_eq!(resolve(flavor), PanelKind::Custom, "flavor {flavor:?}");
        }
    }

    #[test]
    fn resolve_unknown_flavor_falls_back_to_custom() {
        for flavor in ["", "unknown", "some.future.panel", "kore.tunnel.dial"] {
            assert_eq!(
                resolve(flavor),
                PanelKind::Custom,
                "unknown flavor {flavor:?} must fall back to Custom"
            );
            assert_eq!(PanelKind::resolve(flavor), PanelKind::Custom);
        }
    }

    #[test]
    fn validate_config_accepts_shared_panel_config_contract() {
        assert_eq!(validate_config(PanelKind::Browser, None), Ok(()));
        assert_eq!(
            validate_config(PanelKind::Browser, Some(&json!({"url": "http://localhost:3000"}))),
            Ok(())
        );
        assert_eq!(
            validate_config(PanelKind::File, Some(&json!({"path": "/tmp"}))),
            Ok(())
        );
        assert_eq!(
            validate_config(PanelKind::Terminal, Some(&json!({}))),
            Ok(())
        );
        assert_eq!(
            validate_config(PanelKind::Custom, Some(&Value::Null)),
            Ok(())
        );

        let err = validate_config(PanelKind::File, Some(&json!(["not", "an", "object"])))
            .expect_err("non-object panel_config must be rejected");
        assert!(err.contains("panel_config must be a JSON object or null"), "err: {err}");

        let big = "x".repeat(kore_proto::object_model::PANEL_CONFIG_MAX_BYTES + 1);
        let err = validate_config(PanelKind::Browser, Some(&json!({ "url": big })))
            .expect_err("oversized panel_config must be rejected");
        assert!(err.contains("exceeds maximum size"), "err: {err}");
    }

    #[tokio::test]
    async fn terminal_verify_reports_running_and_exited_states() {
        let running = test_block("kore.terminal.shell", None);
        let report = verify(&running, None).await;
        assert!(report.verified);
        assert_eq!(report.source, "daemon-state");
        assert_eq!(report.panel_kind, "terminal");
        assert_eq!(report.flavor.as_deref(), Some(""));
        assert_eq!(report.diagnostics["status"], "running");
        assert_eq!(report.hint, None);

        let mut exited = test_block("terminal", Some(json!({ "flavor": "kore.terminal.shell" })));
        exited.last_exit = Some(LastExit { exit_code: 1, error: None });
        let report = verify(&exited, None).await;
        assert!(!report.verified);
        assert_eq!(report.panel_kind, "terminal");
        assert_eq!(report.flavor.as_deref(), Some("kore.terminal.shell"));
        assert_eq!(report.diagnostics["status"], "exited");
        assert_eq!(
            report.hint.as_deref(),
            Some("terminal block is not running; wake or reopen it")
        );
        let json = report.to_json_value();
        assert_eq!(json["verified"], false);
        assert_eq!(json["hint"], "terminal block is not running; wake or reopen it");

        // Live daemon status (e.g. a dormant checkpointed PTY) takes precedence.
        let report = verify_with_status(&running, Some(BlockStatus::Dormant), None).await;
        assert!(!report.verified);
        assert_eq!(report.diagnostics["status"], "dormant");
    }

    #[tokio::test]
    async fn file_verify_checks_path_existence_and_emptiness() {
        let dir = std::env::temp_dir().join(format!(
            "kore-panel-driver-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("panel.txt");
        std::fs::write(&existing, "hello").unwrap();

        let block = test_block(
            "file",
            Some(json!({ "path": existing.to_string_lossy() })),
        );
        let report = verify(&block, None).await;
        assert!(report.verified, "existing non-empty file must verify: {report:?}");
        assert_eq!(report.source, "server-probe");
        assert_eq!(report.panel_kind, "file");
        assert_eq!(report.diagnostics["exists"], true);
        assert_eq!(report.diagnostics["is_dir"], false);
        assert_eq!(report.diagnostics["non_empty"], true);
        assert_eq!(report.diagnostics["size_bytes"], 5);
        assert_eq!(report.hint, None);

        let missing = dir.join("missing.txt");
        let block = test_block("files", Some(json!({ "path": missing.to_string_lossy() })));
        let report = verify(&block, None).await;
        assert!(!report.verified);
        assert_eq!(report.panel_kind, "file");
        assert_eq!(report.diagnostics["exists"], false);
        assert_eq!(
            report.hint.as_deref(),
            Some("check that the path exists on this node")
        );
        let json = report.to_json_value();
        assert!(json.get("flavor").is_none(), "file report must not carry flavor: {json}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn browser_verify_rejects_invalid_and_blocked_urls_without_network() {
        let block = test_block(
            "browser",
            Some(json!({ "url": "ftp://example.com/resource" })),
        );
        let report = verify(&block, None).await;
        assert!(!report.verified);
        assert_eq!(report.source, "server-probe");
        assert_eq!(report.panel_kind, "browser");
        assert_eq!(report.diagnostics["url"], "ftp://example.com/resource");
        assert!(report.diagnostics["error"]
            .as_str()
            .unwrap_or("")
            .contains("http/https"));
        assert_eq!(
            report.hint.as_deref(),
            Some("use an http(s) URL without embedded credentials")
        );

        let blocked = test_block(
            "kore.browser",
            Some(json!({ "url": "http://169.254.169.254/latest/meta-data" })),
        );
        let report = verify(&blocked, None).await;
        assert!(!report.verified);
        assert_eq!(report.panel_kind, "browser");
        assert_eq!(
            report.hint.as_deref(),
            Some("use an http(s) URL without embedded credentials")
        );

        // Auth-bearing URLs are rejected before any network probe.
        let credentialed = test_block(
            "web",
            Some(json!({ "url": "http://user:pass@127.0.0.1:3000/" })),
        );
        let report = verify(&credentialed, None).await;
        assert!(!report.verified);
        assert_eq!(report.panel_kind, "browser");
        assert!(report.diagnostics["error"]
            .as_str()
            .unwrap_or("")
            .contains("credentials"));
    }

    #[tokio::test]
    async fn custom_panel_verify_uses_custom_driver() {
        let block = test_block(
            "kore.panel.diff",
            Some(json!({ "base": "main", "head": "HEAD" })),
        );
        let report = verify(&block, None).await;
        assert!(report.verified);
        assert_eq!(report.source, "daemon-state");
        assert_eq!(report.panel_kind, "custom");
        assert_eq!(report.flavor.as_deref(), Some("kore.panel.diff"));
        assert_eq!(report.diagnostics["flavor"], "kore.panel.diff");
        assert_eq!(report.hint, None);
    }

    #[tokio::test]
    async fn unknown_flavor_block_falls_back_to_custom_driver() {
        let block = test_block("some.future.panel", Some(json!({ "id": "x" })));
        assert_eq!(resolve(&block.flavor), PanelKind::Custom);
        let report = verify(&block, None).await;
        assert!(report.verified);
        assert_eq!(report.panel_kind, "custom");
        assert_eq!(report.diagnostics["flavor"], "some.future.panel");
    }
}
