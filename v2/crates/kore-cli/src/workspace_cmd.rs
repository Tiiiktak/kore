//! Declarative workspace orchestration (`kore workspace apply|snapshot|diff|undo`).
//!
//! A manifest is a small JSON document describing tabs to create in a session:
//!
//! ```json
//! {
//!   "tabs": [
//!     { "window_label": "dev", "layout": { "block": { "flavor": "terminal", "label": "shell" } } },
//!     { "window_label": "preview", "layout": { "split": {
//!         "direction": "horizontal", "ratio": 0.6,
//!         "before": { "block": { "flavor": "file", "panel_config": { "path": "/repo" } } },
//!         "after":  { "block": { "flavor": "browser", "panel_config": { "url": "http://127.0.0.1:8080/" } } }
//!     } } }
//!   ]
//! }
//! ```
//!
//! `apply` creates every tab with `session.new_window`; if any step fails it
//! compensates by closing the windows it already created and reports any
//! residual ids. Layout changes are atomic at the window level; spawned
//! processes inside closed windows are killed by the daemon on close.
//! `--dry-run` validates the manifest and prints the plan without creating
//! windows or touching the undo journal. `--verify` probes every created block
//! (`POST /api/v2/blocks/:id/verify`) and exits 5 with diagnostics on failure.
//! Every successful apply is recorded in a host-local undo journal
//! (`$KORE_RUNTIME_DIR/workspace-undo.json`, never a network-mounted config
//! dir) so `kore workspace undo` can remove what it created.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use clap::{Args, Subcommand};
use kore_proto::object_model::{
    BlockCloseRequest, BlockView, CloseWindowRequest, LayoutSpec, NewWindowRequest,
    NewWindowResponse, SessionId, SessionRequest, SessionView, ViewLayoutNode,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::exit::CliExitError;
use crate::v21_rpc::{print_json_pretty, validate_cli_label, V21Client};

const MAX_UNDO_ENTRIES: usize = 20;

#[derive(Subcommand, Debug)]
pub enum WorkspaceAction {
    /// Apply a declarative manifest atomically (rolls back created windows on failure)
    Apply(WorkspaceApplyArgs),
    /// Print the live session layout as a manifest
    Snapshot(WorkspaceSnapshotArgs),
    /// Compare a manifest against the live session layout
    Diff(WorkspaceDiffArgs),
    /// Undo the most recent `workspace apply` (closes the windows it created)
    Undo(WorkspaceUndoArgs),
}

#[derive(Args, Debug, Clone)]
pub struct WorkspaceApplyArgs {
    /// Manifest JSON file path, or `-` to read stdin
    #[arg(short = 'f', long = "file")]
    pub file: String,
    /// Target session (overrides manifest `session`)
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Retry-safe idempotency key base (same key returns the earlier windows)
    #[arg(long = "idempotency-key")]
    pub idempotency_key: Option<String>,
    /// Validate the manifest and print the creation plan without creating anything
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Verify every created block/panel after apply (exit 5 with diagnostics on failure)
    #[arg(long = "verify")]
    pub verify: bool,
    /// Output result as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct WorkspaceSnapshotArgs {
    /// Target session
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Output manifest as JSON (always true for snapshot; kept for symmetry)
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct WorkspaceDiffArgs {
    /// Manifest JSON file path, or `-` to read stdin
    #[arg(short = 'f', long = "file")]
    pub file: String,
    /// Target session
    #[arg(short = 's', long = "session")]
    pub session: Option<String>,
    /// Output diff as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct WorkspaceUndoArgs {
    /// Output result as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default)]
    pub tabs: Vec<WorkspaceTab>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTab {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_label: Option<String>,
    pub layout: LayoutSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UndoWindow {
    window_id: String,
    block_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UndoEntry {
    session_id: String,
    windows: Vec<UndoWindow>,
    created_at: u64,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

const UNDO_JOURNAL_FILE: &str = "workspace-undo.json";

/// Undo journal path inside a host-local runtime directory.
fn runtime_undo_journal_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(UNDO_JOURNAL_FILE)
}

/// Host-local undo journal path: `$KORE_RUNTIME_DIR` when set, otherwise
/// [`crate::hosts::default_runtime_dir`] (`$XDG_RUNTIME_DIR/kore` or
/// `/tmp/kore-v2-<euid>`). Never defaults to `~/.config`, which may sit on a
/// shared network mount (GPFS/NFS) where hot writes block the host.
fn undo_journal_path() -> PathBuf {
    runtime_undo_journal_path(&crate::hosts::default_runtime_dir())
}

/// Legacy (pre-0.8.5) config-dir journal path, consulted read-only when the
/// host-local journal does not exist yet (one-release read migration).
fn legacy_undo_journal_path_from(xdg_config_home: Option<&str>, home: Option<&str>) -> PathBuf {
    if let Some(xdg) = xdg_config_home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("kore").join(UNDO_JOURNAL_FILE);
    }
    let home = home
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/tmp");
    PathBuf::from(home)
        .join(".config")
        .join("kore")
        .join(UNDO_JOURNAL_FILE)
}

fn legacy_undo_journal_path() -> PathBuf {
    let xdg = std::env::var("XDG_CONFIG_HOME").ok();
    let home = std::env::var("HOME").ok();
    legacy_undo_journal_path_from(xdg.as_deref(), home.as_deref())
}

fn read_journal_file(path: &Path) -> std::result::Result<Vec<UndoEntry>, std::io::Error> {
    let raw = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str::<Vec<UndoEntry>>(&raw).unwrap_or_default())
}

/// Load the undo stack from `runtime_path`, falling back once to `legacy_path`
/// when the host-local journal does not exist yet.
fn load_journal_from(runtime_path: &Path, legacy_path: Option<&Path>) -> Vec<UndoEntry> {
    match read_journal_file(runtime_path) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => legacy_path
            .and_then(|p| read_journal_file(p).ok())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

fn load_journal() -> Vec<UndoEntry> {
    let runtime = undo_journal_path();
    let legacy = legacy_undo_journal_path();
    load_journal_from(&runtime, Some(legacy.as_path()))
}

fn save_journal_to(path: &Path, entries: &[UndoEntry]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            kore_proto::fs_sec::ensure_private_dir(parent)
                .map_err(|e| CliExitError::runtime(format!("create {}: {e}", parent.display())))?;
        }
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(entries)?)
        .map_err(|e| CliExitError::runtime(format!("write {}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| CliExitError::runtime(format!("rename {}: {e}", path.display())))?;
    Ok(())
}

fn save_journal(entries: &[UndoEntry]) -> Result<()> {
    save_journal_to(&undo_journal_path(), entries)
}

fn read_manifest(file: &str) -> Result<WorkspaceManifest> {
    let text = if file == "-" {
        use std::io::Read;
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CliExitError::runtime(format!("read stdin: {e}")))?;
        buf
    } else {
        std::fs::read_to_string(file)
            .map_err(|e| CliExitError::runtime(format!("read {file}: {e}")))?
    };
    let manifest: WorkspaceManifest = serde_json::from_str(&text)
        .map_err(|e| CliExitError::usage(format!("invalid workspace manifest: {e}")))?;
    for tab in &manifest.tabs {
        if let Some(ref lbl) = tab.window_label {
            validate_cli_label(lbl)?;
        }
    }
    Ok(manifest)
}

/// Reject manifests the daemon would reject before any window is created.
fn validate_manifest(manifest: &WorkspaceManifest) -> Result<()> {
    if manifest.tabs.is_empty() {
        return Err(CliExitError::usage("manifest has no tabs").into());
    }
    for (idx, tab) in manifest.tabs.iter().enumerate() {
        tab.layout.validate().map_err(|msg| {
            CliExitError::usage(format!("invalid workspace manifest: tab {idx}: {msg}"))
        })?;
    }
    Ok(())
}

/// True when `KORE_OUTPUT=json` requests machine-readable output (matching
/// `wants_json_output` in `main.rs`, which is private to the binary root).
fn env_json_requested() -> bool {
    std::env::var("KORE_OUTPUT")
        .map(|v| v.trim().eq_ignore_ascii_case("json"))
        .unwrap_or(false)
}

fn block_plan_value(b: &kore_proto::object_model::BlockSpec) -> Value {
    let mut out = Map::new();
    out.insert("flavor".into(), json!(manifest_flavor(&b.flavor)));
    if let Some(ref lbl) = b.label {
        if !lbl.trim().is_empty() {
            out.insert("label".into(), json!(lbl));
        }
    }
    if let Some(ref pc) = b.panel_config {
        out.insert("panel_config".into(), pc.clone());
    }
    if let Some(ref opts) = b.options {
        out.insert("options".into(), opts.clone());
    }
    if let Some(ref host) = b.host {
        out.insert("host".into(), json!(host));
    }
    Value::Object(out)
}

/// Describe what `workspace apply` would create, without any side effects.
fn build_apply_plan(manifest: &WorkspaceManifest, session_id: &SessionId, verify: bool) -> Value {
    let mut tabs: Vec<Value> = Vec::with_capacity(manifest.tabs.len());
    let mut block_count = 0usize;
    for (idx, tab) in manifest.tabs.iter().enumerate() {
        let blocks: Vec<Value> = tab
            .layout
            .blocks()
            .into_iter()
            .map(block_plan_value)
            .collect();
        block_count += blocks.len();
        let mut out = Map::new();
        out.insert("index".into(), json!(idx));
        if let Some(ref lbl) = tab.window_label {
            out.insert("window_label".into(), json!(lbl));
        }
        out.insert("blocks".into(), Value::Array(blocks));
        tabs.push(Value::Object(out));
    }
    json!({
        "ok": true,
        "dry_run": true,
        "action": "workspace.apply",
        "risk": crate::policy::command_risk_level("workspace.apply"),
        "session_id": session_id.0,
        "window_count": manifest.tabs.len(),
        "block_count": block_count,
        "verify": verify,
        "tabs": tabs,
    })
}

fn print_apply_plan(plan: &Value) {
    let risk = plan["risk"].as_str().unwrap_or("R2");
    let sid = plan["session_id"].as_str().unwrap_or("");
    println!(
        "workspace apply plan (dry-run, risk {risk}): would create {} window(s), {} block(s) in session {sid}",
        plan["window_count"].as_u64().unwrap_or(0),
        plan["block_count"].as_u64().unwrap_or(0),
    );
    if let Some(tabs) = plan["tabs"].as_array() {
        for tab in tabs {
            let idx = tab["index"].as_u64().unwrap_or(0);
            let label = match tab["window_label"].as_str() {
                Some(l) => format!(" \"{l}\""),
                None => " (unlabeled)".to_string(),
            };
            let blocks = tab["blocks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            println!("  [{idx}] window{label}: {} block(s)", blocks.len());
            for b in blocks {
                let mut desc = b["flavor"].as_str().unwrap_or("?").to_string();
                if let Some(l) = b["label"].as_str() {
                    desc.push_str(&format!(" label=\"{l}\""));
                }
                if let Some(h) = b["host"].as_str() {
                    desc.push_str(&format!(" host={h}"));
                }
                if let Some(pc) = b.get("panel_config") {
                    if !pc.is_null() {
                        desc.push_str(&format!(" panel_config={pc}"));
                    }
                }
                if let Some(opts) = b.get("options") {
                    if !opts.is_null() {
                        desc.push_str(&format!(" options={opts}"));
                    }
                }
                println!("      - {desc}");
            }
        }
    }
    if plan["verify"].as_bool().unwrap_or(false) {
        println!("  --verify: created blocks will be verified after apply");
    }
}

fn print_applied_windows(created: &[UndoWindow], sid: &SessionId) {
    println!("applied {} window(s) to session {}", created.len(), sid.0);
    for w in created {
        println!("  {} ({} blocks)", w.window_id, w.block_ids.len());
    }
}

/// Normalize a `POST /api/v2/blocks/:id/verify` response into a self-contained
/// verify report (`verified`, `panel_kind`, `diagnostics`, `hint`).
fn interpret_verify_response(resp: &Value) -> Value {
    let mut report = resp.get("verify").cloned().unwrap_or_else(|| json!({}));
    if !report.is_object() {
        report = json!({});
    }
    let verified = resp["verified"]
        .as_bool()
        .or_else(|| report["verified"].as_bool())
        .unwrap_or(false);
    report["verified"] = json!(verified);
    if report.get("hint").map(Value::is_null).unwrap_or(true) {
        if let Some(h) = resp["hint"].as_str() {
            report["hint"] = json!(h);
        }
    }
    report
}

fn verify_request_failure(err: &anyhow::Error) -> Value {
    json!({
        "verified": false,
        "source": "cli",
        "diagnostics": { "error": format!("{err:#}") },
        "hint": "verify request failed",
    })
}

/// Probe one created block with `POST /api/v2/blocks/:id/verify` (the same
/// daemon probe as `kore block verify` / `kore open --verify`).
async fn verify_block_panel(v21: &V21Client, block_id: &str) -> Value {
    let path = format!(
        "/api/v2/blocks/{}/verify",
        crate::client::pct_encode(block_id)
    );
    match v21.raw_client().api("POST", &path, Some(&json!({}))).await {
        Ok(resp) => interpret_verify_response(&resp),
        Err(e) => verify_request_failure(&e),
    }
}

fn summarize_verify(rows: Vec<Value>) -> Value {
    let total = rows.len();
    let failed: Vec<Value> = rows
        .iter()
        .filter(|r| r["verified"].as_bool() != Some(true))
        .cloned()
        .collect();
    let verified = total - failed.len();
    json!({
        "ok": failed.is_empty(),
        "total": total,
        "verified": verified,
        "failed_count": failed.len(),
        "failed": failed,
        "blocks": rows,
    })
}

async fn resolve_session_id(v21: &V21Client, session: Option<&str>) -> Result<SessionId> {
    let t = v21.resolve_session(session).await?;
    t.session_id
        .ok_or_else(|| CliExitError::not_found("session target not found").into())
}

fn manifest_digest(manifest: &WorkspaceManifest) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(manifest)
        .unwrap_or_default()
        .hash(&mut h);
    format!("{:016x}", h.finish())
}

/// Close one window via `session.close_window`; returns `Ok(())` or the error text.
async fn close_window_best_effort(
    v21: &V21Client,
    session_id: &SessionId,
    window_id: &str,
) -> std::result::Result<(), String> {
    let req = CloseWindowRequest {
        session_id: session_id.clone(),
        undoable: Some(false),
        window_id: Some(kore_proto::object_model::WindowId::new(window_id)),
    };
    let payload = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    match v21
        .call_raw(
            "session.close_window",
            Some(&payload),
            kore_proto::object_model::CliCommand::Api,
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{e:#}")),
    }
}

async fn close_block_best_effort(
    v21: &V21Client,
    session_id: &SessionId,
    block_id: &str,
) -> std::result::Result<(), String> {
    let req = BlockCloseRequest {
        session_id: session_id.clone(),
        block_id: Some(kore_proto::object_model::BlockId::new(block_id)),
        window_id: None,
        keep_last: None,
        undoable: Some(false),
    };
    let payload = serde_json::to_value(&req).map_err(|e| e.to_string())?;
    match v21
        .call_raw(
            "block.close",
            Some(&payload),
            kore_proto::object_model::CliCommand::Api,
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{e:#}")),
    }
}

async fn cmd_apply(v21: &V21Client, args: WorkspaceApplyArgs) -> Result<()> {
    let manifest = read_manifest(&args.file)?;
    validate_manifest(&manifest)?;
    let want_json = args.json || env_json_requested();
    let session_hint = args
        .session
        .as_deref()
        .or(manifest.session.as_deref());

    if args.dry_run {
        // Validation is local; target resolution is read-only. Nothing is
        // created and the undo journal is never touched.
        let sid = resolve_session_id(v21, session_hint).await?;
        let plan = build_apply_plan(&manifest, &sid, args.verify);
        if want_json {
            print_json_pretty(&plan)?;
        } else {
            print_apply_plan(&plan);
        }
        return Ok(());
    }

    let sid = resolve_session_id(v21, session_hint).await?;
    // Retries with the same `--idempotency-key` return the earlier windows; without
    // one, every apply is a fresh operation (so undo + re-apply creates new tabs).
    let key_base = match args.idempotency_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => k.to_string(),
        None => format!("ws-{}-{}", manifest_digest(&manifest), uuid::Uuid::new_v4().simple()),
    };

    let mut created: Vec<UndoWindow> = Vec::new();
    let mut failure: Option<String> = None;

    for (idx, tab) in manifest.tabs.iter().enumerate() {
        let req = NewWindowRequest {
            session_id: sid.clone(),
            focus: Some(false),
            idempotency_key: Some(format!("{key_base}-{idx}")),
            layout: Some(tab.layout.clone()),
            window_label: tab.window_label.clone(),
            flavor: None,
            panel_config: None,
            label: None,
        };
        match v21.call::<_, NewWindowResponse>("session.new_window", &req).await {
            Ok(resp) => {
                created.push(UndoWindow {
                    window_id: resp.window_id.0,
                    block_ids: resp.block_ids.into_iter().map(|b| b.0).collect(),
                });
            }
            Err(e) => {
                failure = Some(format!("{e:#}"));
                break;
            }
        }
    }

    if let Some(err) = failure {
        // Compensate: close windows created so far (newest first), then report residuals.
        let mut residual: Vec<String> = Vec::new();
        for w in created.iter().rev() {
            if let Err(close_err) = close_window_best_effort(v21, &sid, &w.window_id).await {
                // Fall back to closing each block individually.
                for bid in &w.block_ids {
                    if let Err(be) = close_block_best_effort(v21, &sid, bid).await {
                        residual.push(format!("{}: {be}", w.window_id));
                        let _ = close_err;
                    }
                }
            }
        }
        let report = json!({
            "ok": false,
            "error": {
                "code": "apply_failed",
                "message": err,
                "rolled_back": created.iter().map(|w| w.window_id.clone()).collect::<Vec<_>>(),
                "residual": residual,
            }
        });
        if want_json {
            print_json_pretty(&report)?;
        } else {
            eprintln!("workspace apply failed: {err}");
            eprintln!(
                "rolled back {} window(s); residual={}",
                created.len(),
                residual.len()
            );
        }
        return Err(CliExitError::runtime(format!(
            "workspace apply failed: {err} (rolled back {} window(s), residual {})",
            created.len(),
            residual.len()
        ))
        .into());
    }

    // Record undo entry (bounded stack). Saved before optional verification so
    // a failed `--verify` stays removable via `kore workspace undo`.
    let mut journal = load_journal();
    journal.push(UndoEntry {
        session_id: sid.0.clone(),
        windows: created.clone(),
        created_at: unix_now(),
    });
    if journal.len() > MAX_UNDO_ENTRIES {
        let excess = journal.len() - MAX_UNDO_ENTRIES;
        journal.drain(0..excess);
    }
    save_journal(&journal)?;

    let mut verify_summary: Option<Value> = None;
    if args.verify {
        let mut rows: Vec<Value> = Vec::new();
        for w in &created {
            for bid in &w.block_ids {
                let report = verify_block_panel(v21, bid).await;
                let verified = report["verified"].as_bool().unwrap_or(false);
                rows.push(json!({
                    "block_id": bid,
                    "window_id": w.window_id,
                    "verified": verified,
                    "verify": report,
                }));
            }
        }
        verify_summary = Some(summarize_verify(rows));
    }

    let verify_failed = verify_summary
        .as_ref()
        .is_some_and(|v| v["ok"].as_bool() != Some(true));
    let mut report = json!({
        "ok": !verify_failed,
        "session_id": sid.0,
        "windows": created.iter().map(|w| json!({
            "window_id": w.window_id,
            "block_ids": w.block_ids,
        })).collect::<Vec<_>>(),
    });
    if let Some(v) = &verify_summary {
        report["verify"] = v.clone();
    }
    if verify_failed {
        let v = verify_summary
            .as_ref()
            .expect("verify failure implies summary");
        let failed = v["failed_count"].as_u64().unwrap_or(0);
        let total = v["total"].as_u64().unwrap_or(0);
        let msg = format!("{failed} of {total} created block(s) failed verification");
        report["error"] = json!({
            "code": "verify_failed",
            "message": msg,
        });
        if want_json {
            print_json_pretty(&report)?;
        } else {
            print_applied_windows(&created, &sid);
            eprintln!("workspace verify failed: {msg}");
            if let Some(failed_rows) = v["failed"].as_array() {
                for row in failed_rows {
                    let bid = row["block_id"].as_str().unwrap_or("?");
                    let verify = &row["verify"];
                    let hint = verify["hint"].as_str().unwrap_or("verification failed");
                    eprintln!("  {bid}: {hint}");
                    let diag = &verify["diagnostics"];
                    if !diag.is_null() {
                        eprintln!("    diagnostics: {diag}");
                    }
                }
            }
            eprintln!("created windows remain journaled; run `kore workspace undo` to remove them");
        }
        return Err(CliExitError::verify(format!("workspace apply verify failed: {msg}")).into());
    }

    if want_json {
        print_json_pretty(&report)?;
    } else {
        print_applied_windows(&created, &sid);
        if let Some(v) = &verify_summary {
            println!("verified {} block(s)", v["verified"].as_u64().unwrap_or(0));
        }
    }
    Ok(())
}

/// Normalize a stored canonical flavor back to the short manifest alias
/// (`kore.terminal.shell` -> `terminal`) so snapshots diff cleanly against manifests.
fn manifest_flavor(flavor: &str) -> String {
    match flavor {
        "" | "terminal" | "shell" | "kore.terminal" | "kore.terminal.shell" => "terminal".to_string(),
        "files" | "file" | "kore.file" | "kore.file.browser" => "file".to_string(),
        "web" | "browser" | "kore.browser" | "kore.browser.view" => "browser".to_string(),
        other => other.to_string(),
    }
}

/// Default short label the daemon assigns when a block has no explicit label.
fn default_short_label(short_flavor: &str) -> &'static str {
    match short_flavor {
        "terminal" => "shell",
        "file" => "file",
        "browser" => "browser",
        _ => "",
    }
}

fn block_to_spec_value(b: &BlockView) -> Value {
    let mut spec = Map::new();
    let short = manifest_flavor(&b.flavor);
    spec.insert("flavor".into(), json!(short));
    // Omit the auto-generated default label so snapshots diff cleanly against
    // manifests that did not specify a label.
    if !b.label.is_empty() && b.label != default_short_label(&short) {
        spec.insert("label".into(), json!(b.label));
    }
    if let Some(ref pc) = b.panel_config {
        spec.insert("panel_config".into(), pc.clone());
    }
    json!({ "block": Value::Object(spec) })
}

fn layout_node_to_spec(node: &ViewLayoutNode, blocks: &HashMap<&str, &BlockView>) -> Option<Value> {
    if let Some(ref bid) = node.block_id {
        let b = blocks.get(bid.as_str())?;
        return Some(block_to_spec_value(b));
    }
    if let Some(ref sp) = node.split {
        let before = layout_node_to_spec(&sp.before, blocks)?;
        let after = layout_node_to_spec(&sp.after, blocks)?;
        return Some(json!({
            "split": {
                "direction": sp.direction,
                "ratio": sp.ratio,
                "before": before,
                "after": after,
            }
        }));
    }
    None
}

fn view_to_manifest(view: &SessionView) -> WorkspaceManifest {
    let mut tabs = Vec::new();
    for win in &view.windows {
        let tiled = win
            .layers
            .iter()
            .find(|l| matches!(l.kind, kore_proto::object_model::LayerKind::Tiled))
            .or_else(|| win.layers.first());
        let Some(layer) = tiled else { continue };
        let blocks: HashMap<&str, &BlockView> = layer
            .blocks
            .iter()
            .map(|b| (b.block_id.as_str(), b))
            .collect();
        let layout_val = layer
            .layout
            .as_ref()
            .and_then(|n| layout_node_to_spec(n, &blocks))
            .or_else(|| layer.blocks.first().map(block_to_spec_value));
        let Some(layout_val) = layout_val else { continue };
        let layout: LayoutSpec = match serde_json::from_value(layout_val) {
            Ok(l) => l,
            Err(_) => continue,
        };
        tabs.push(WorkspaceTab {
            window_label: if win.label.is_empty() {
                None
            } else {
                Some(win.label.clone())
            },
            layout,
        });
    }
    WorkspaceManifest {
        session: Some(view.label.clone()),
        tabs,
    }
}

async fn cmd_snapshot(v21: &V21Client, args: WorkspaceSnapshotArgs) -> Result<()> {
    let sid = resolve_session_id(v21, args.session.as_deref()).await?;
    let view: SessionView = v21
        .call("session.view", &SessionRequest { session_id: sid })
        .await?;
    let manifest = view_to_manifest(&view);
    print_json_pretty(&serde_json::to_value(&manifest)?)?;
    Ok(())
}

/// Canonicalize a layout JSON value for diffing: normalize flavor aliases and
/// drop labels that equal the daemon's auto-generated default label.
fn normalize_layout_value(v: &Value) -> Value {
    if let Some(block) = v.get("block").and_then(Value::as_object) {
        let short = manifest_flavor(
            block
                .get("flavor")
                .and_then(Value::as_str)
                .unwrap_or("terminal"),
        );
        let mut out = Map::new();
        out.insert("flavor".into(), json!(short));
        if let Some(lbl) = block.get("label").and_then(Value::as_str) {
            if !lbl.is_empty() && lbl != default_short_label(&short) {
                out.insert("label".into(), json!(lbl));
            }
        }
        for k in ["panel_config", "options", "host"] {
            if let Some(val) = block.get(k) {
                out.insert(k.to_string(), val.clone());
            }
        }
        return json!({ "block": Value::Object(out) });
    }
    if let Some(split) = v.get("split").and_then(Value::as_object) {
        let mut out = Map::new();
        if let Some(d) = split.get("direction") {
            out.insert("direction".into(), d.clone());
        }
        if let Some(r) = split.get("ratio") {
            out.insert("ratio".into(), r.clone());
        }
        if let Some(b) = split.get("before") {
            out.insert("before".into(), normalize_layout_value(b));
        }
        if let Some(a) = split.get("after") {
            out.insert("after".into(), normalize_layout_value(a));
        }
        return json!({ "split": Value::Object(out) });
    }
    v.clone()
}

async fn cmd_diff(v21: &V21Client, args: WorkspaceDiffArgs) -> Result<()> {
    let manifest = read_manifest(&args.file)?;
    let session_hint = args
        .session
        .as_deref()
        .or(manifest.session.as_deref());
    let sid = resolve_session_id(v21, session_hint).await?;
    let view: SessionView = v21
        .call("session.view", &SessionRequest { session_id: sid.clone() })
        .await?;
    let live = view_to_manifest(&view);

    let mut diffs: Vec<Value> = Vec::new();
    let max_tabs = manifest.tabs.len().max(live.tabs.len());
    for i in 0..max_tabs {
        match (manifest.tabs.get(i), live.tabs.get(i)) {
            (Some(m), None) => diffs.push(json!({
                "tab": i, "field": "tab", "manifest": "present", "live": "missing",
                "window_label": m.window_label,
            })),
            (None, Some(l)) => diffs.push(json!({
                "tab": i, "field": "tab", "manifest": "missing", "live": "present",
                "window_label": l.window_label,
            })),
            (Some(m), Some(l)) => {
                if m.window_label != l.window_label {
                    diffs.push(json!({
                        "tab": i, "field": "window_label",
                        "manifest": m.window_label, "live": l.window_label,
                    }));
                }
                let ml = normalize_layout_value(&serde_json::to_value(&m.layout)?);
                let ll = normalize_layout_value(&serde_json::to_value(&l.layout)?);
                if ml != ll {
                    diffs.push(json!({
                        "tab": i, "field": "layout",
                        "manifest": ml, "live": ll,
                    }));
                }
            }
            (None, None) => {}
        }
    }
    let equal = diffs.is_empty();
    let want_json = args.json || env_json_requested();
    if want_json {
        print_json_pretty(&json!({
            "ok": true,
            "session_id": sid.0,
            "equal": equal,
            "differences": diffs,
        }))?;
    } else if equal {
        println!("workspace matches live layout ({} tabs)", manifest.tabs.len());
    } else {
        println!("workspace differs ({} difference(s)):", diffs.len());
        for d in &diffs {
            println!("  {}", serde_json::to_string(d)?);
        }
    }
    Ok(())
}

async fn cmd_undo(v21: &V21Client, args: WorkspaceUndoArgs) -> Result<()> {
    let mut journal = load_journal();
    let Some(entry) = journal.pop() else {
        return Err(CliExitError::runtime("nothing to undo: workspace undo journal is empty").into());
    };
    let sid = SessionId::new(entry.session_id.clone());
    let mut closed: Vec<String> = Vec::new();
    let mut residual: Vec<String> = Vec::new();
    for w in entry.windows.iter().rev() {
        match close_window_best_effort(v21, &sid, &w.window_id).await {
            Ok(()) => closed.push(w.window_id.clone()),
            Err(e) => {
                let mut any_block_closed = false;
                for bid in &w.block_ids {
                    if close_block_best_effort(v21, &sid, bid).await.is_ok() {
                        any_block_closed = true;
                    }
                }
                if any_block_closed {
                    closed.push(w.window_id.clone());
                } else {
                    residual.push(format!("{}: {e}", w.window_id));
                }
            }
        }
    }
    save_journal(&journal)?;
    let report = json!({
        "ok": true,
        "action": "workspace.undo",
        "risk": crate::policy::command_risk_level("workspace.undo"),
        "session_id": sid.0,
        "closed": closed,
        "residual": residual,
    });
    if args.json || env_json_requested() {
        print_json_pretty(&report)?;
    } else {
        println!("undid workspace apply: closed {} window(s)", closed.len());
        for r in &residual {
            eprintln!("  residual: {r}");
        }
    }
    Ok(())
}

pub async fn dispatch_workspace(v21: &V21Client, action: WorkspaceAction) -> Result<()> {
    match action {
        WorkspaceAction::Apply(args) => cmd_apply(v21, args).await,
        WorkspaceAction::Snapshot(args) => cmd_snapshot(v21, args).await,
        WorkspaceAction::Diff(args) => cmd_diff(v21, args).await,
        WorkspaceAction::Undo(args) => cmd_undo(v21, args).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::object_model::{BlockId, SplitDirection, WindowId};

    fn block(id: &str, flavor: &str, label: &str) -> BlockView {
        BlockView {
            block_id: BlockId::new(id),
            label: label.into(),
            flavor: flavor.into(),
            ..Default::default()
        }
    }

    #[test]
    fn view_to_manifest_roundtrips_split_tree() {
        let b1 = block("block:b1", "terminal", "shell");
        let b2 = block("block:b2", "browser", "web");
        let node = ViewLayoutNode {
            rect: [0.0, 0.0, 1.0, 1.0],
            block_id: None,
            split: Some(Box::new(kore_proto::object_model::ViewSplit {
                split_id: kore_proto::object_model::SplitId::new("split:s1"),
                direction: SplitDirection::Horizontal,
                ratio: 0.6,
                before: ViewLayoutNode {
                    rect: [0.0, 0.0, 0.6, 1.0],
                    block_id: Some(BlockId::new("block:b1")),
                    split: None,
                },
                after: ViewLayoutNode {
                    rect: [0.6, 0.0, 0.4, 1.0],
                    block_id: Some(BlockId::new("block:b2")),
                    split: None,
                },
            })),
        };
        let layer = kore_proto::object_model::LayerView {
            layer_id: kore_proto::object_model::LayerId::new("layer:l1"),
            kind: kore_proto::object_model::LayerKind::Tiled,
            bounds: [0.0, 0.0, 1.0, 1.0],
            layout: Some(node),
            blocks: vec![b1, b2],
            state: None,
        };
        let view = SessionView {
            revision: 1,
            session_id: SessionId::new("session:s1"),
            label: "default".into(),
            active_window_id: Some(WindowId::new("window:w1")),
            windows: vec![kore_proto::object_model::WindowView {
                window_id: WindowId::new("window:w1"),
                label: "dev".into(),
                focused_block_id: None,
                layers: vec![layer],
                tiled_zoomed_block_id: None,
                zoomed_block_id: None,
            }],
        };
        let manifest = view_to_manifest(&view);
        assert_eq!(manifest.tabs.len(), 1);
        assert_eq!(manifest.tabs[0].window_label.as_deref(), Some("dev"));
        let v = serde_json::to_value(&manifest).unwrap();
        assert_eq!(v["tabs"][0]["layout"]["split"]["direction"], "horizontal");
        assert_eq!(v["tabs"][0]["layout"]["split"]["before"]["block"]["flavor"], "terminal");
        assert_eq!(v["tabs"][0]["layout"]["split"]["after"]["block"]["label"], "web");
    }

    #[test]
    fn manifest_parses_layout_and_rejects_unknown_fields() {
        let ok: WorkspaceManifest = serde_json::from_str(r#"{
            "tabs": [
              {"window_label": "a", "layout": {"block": {"flavor": "file", "panel_config": {"path": "/tmp"}}}},
              {"layout": {"split": {"direction": "vertical", "ratio": 0.5,
                 "before": {"block": {}}, "after": {"block": {"flavor": "browser", "panel_config": {"url": "http://x/"}}}}}}
            ]
        }"#).unwrap();
        assert_eq!(ok.tabs.len(), 2);
        let bad = serde_json::from_str::<WorkspaceManifest>(r#"{"tabs": [], "bogus": 1}"#);
        assert!(bad.is_err());
    }

    #[test]
    fn manifest_digest_is_deterministic() {
        let m: WorkspaceManifest = serde_json::from_str(r#"{"tabs":[{"layout":{"block":{}}}]}"#).unwrap();
        assert_eq!(manifest_digest(&m), manifest_digest(&m));
        let m2: WorkspaceManifest = serde_json::from_str(r#"{"tabs":[]}"#).unwrap();
        assert_ne!(manifest_digest(&m), manifest_digest(&m2));
    }

    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "kore-ws-{tag}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn with_env_vars<T>(vars: &[(&str, Option<&str>)], f: impl FnOnce() -> T) -> T {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved: Vec<(String, Option<String>)> = vars
            .iter()
            .map(|(k, _)| ((*k).to_string(), std::env::var(k).ok()))
            .collect();
        for (k, v) in vars {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
        let out = f();
        for (k, old) in saved {
            match old {
                Some(v) => std::env::set_var(&k, v),
                None => std::env::remove_var(&k),
            }
        }
        out
    }

    fn undo_entry(session: &str, window: &str, blocks: &[&str], created_at: u64) -> UndoEntry {
        UndoEntry {
            session_id: session.into(),
            windows: vec![UndoWindow {
                window_id: window.into(),
                block_ids: blocks.iter().map(|s| (*s).to_string()).collect(),
            }],
            created_at,
        }
    }

    #[test]
    fn workspace_undo_journal_path_prefers_kore_runtime_dir() {
        let dir = TempDir::new("rt-path");
        let rt = dir.path().join("run");
        let rt_s = rt.to_str().unwrap().to_string();
        let path = with_env_vars(&[("KORE_RUNTIME_DIR", Some(&rt_s))], undo_journal_path);
        assert_eq!(path, runtime_undo_journal_path(&rt));
        assert_eq!(path, rt.join("workspace-undo.json"));
    }

    #[test]
    fn workspace_undo_journal_path_falls_back_to_private_runtime_dir() {
        let dir = TempDir::new("xdg-path");
        let xdg = dir.path().join("xdg-rt");
        let xdg_s = xdg.to_str().unwrap().to_string();
        let path = with_env_vars(
            &[
                ("KORE_RUNTIME_DIR", None),
                ("XDG_RUNTIME_DIR", Some(&xdg_s)),
                ("HOME", Some("/nonexistent-home-on-network")),
            ],
            undo_journal_path,
        );
        // Never writes to $HOME/.config; it lives under the runtime dir.
        assert_eq!(path, xdg.join("kore").join("workspace-undo.json"));
    }

    #[test]
    fn workspace_legacy_journal_path_selection() {
        assert_eq!(
            legacy_undo_journal_path_from(Some("/cfg"), Some("/srv/legacy-user")),
            PathBuf::from("/cfg/kore/workspace-undo.json")
        );
        assert_eq!(
            legacy_undo_journal_path_from(Some("  "), Some("/srv/legacy-user")),
            PathBuf::from("/srv/legacy-user/.config/kore/workspace-undo.json")
        );
        assert_eq!(
            legacy_undo_journal_path_from(None, None),
            PathBuf::from("/tmp/.config/kore/workspace-undo.json")
        );
    }

    #[test]
    fn workspace_journal_legacy_fallback_read_and_host_local_write() {
        let dir = TempDir::new("journal-migrate");
        let runtime = dir.path().join("run");
        let legacy = dir
            .path()
            .join("config")
            .join("kore")
            .join("workspace-undo.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let legacy_entries = vec![undo_entry("session:s1", "window:w1", &["block:b1"], 11)];
        std::fs::write(&legacy, serde_json::to_vec_pretty(&legacy_entries).unwrap()).unwrap();

        // New host-local journal is absent -> one-release legacy read fallback.
        let runtime_path = runtime_undo_journal_path(&runtime);
        assert!(!runtime_path.exists());
        let loaded = load_journal_from(&runtime_path, Some(legacy.as_path()));
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].session_id, "session:s1");
        assert_eq!(loaded[0].windows[0].window_id, "window:w1");

        // Saving writes the new host-local path and creates its dir as 0700.
        save_journal_to(&runtime_path, &loaded).unwrap();
        assert!(runtime_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&runtime).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "runtime journal dir must be private");
        }
        // Legacy file is left untouched (read-only migration).
        let legacy_after: Vec<UndoEntry> =
            serde_json::from_slice(&std::fs::read(&legacy).unwrap()).unwrap();
        assert_eq!(legacy_after.len(), 1);

        // Once the host-local file exists it shadows the legacy file.
        let newer = vec![
            undo_entry("session:s1", "window:w1", &["block:b1"], 11),
            undo_entry("session:s2", "window:w2", &["block:b2"], 12),
        ];
        save_journal_to(&runtime_path, &newer).unwrap();
        let loaded = load_journal_from(&runtime_path, Some(legacy.as_path()));
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[1].windows[0].window_id, "window:w2");
    }

    #[test]
    fn workspace_manifest_validation_rejects_bad_layouts_without_side_effects() {
        use crate::exit::{classify_error, EXIT_USAGE};

        let ok: WorkspaceManifest = serde_json::from_str(
            r#"{"tabs":[{"window_label":"dev","layout":{"block":{"flavor":"terminal"}}}]}"#,
        )
        .unwrap();
        assert!(validate_manifest(&ok).is_ok());

        let empty: WorkspaceManifest = serde_json::from_str(r#"{"tabs":[]}"#).unwrap();
        let err = validate_manifest(&empty).unwrap_err();
        assert_eq!(classify_error(&err), EXIT_USAGE);

        let bad_ratio: WorkspaceManifest = serde_json::from_str(
            r#"{"tabs":[{"layout":{"split":{"direction":"horizontal","ratio":1.5,
                "before":{"block":{}},"after":{"block":{}}}}}]}"#,
        )
        .unwrap();
        let err = validate_manifest(&bad_ratio).unwrap_err();
        assert_eq!(classify_error(&err), EXIT_USAGE);
        assert!(err.to_string().contains("split ratio"), "err: {err}");

        let bad_flavor: WorkspaceManifest =
            serde_json::from_str(r#"{"tabs":[{"layout":{"block":{"flavor":"   "}}}]}"#).unwrap();
        let err = validate_manifest(&bad_flavor).unwrap_err();
        assert_eq!(classify_error(&err), EXIT_USAGE);
    }

    #[test]
    fn workspace_dry_run_plan_lists_windows_blocks_and_risk() {
        let m: WorkspaceManifest = serde_json::from_str(
            r#"{
                "session": "dev",
                "tabs": [
                  {"window_label":"dev","layout":{"block":{"flavor":"terminal","label":"shell","options":{"cwd":"/tmp"}}}},
                  {"window_label":"preview","layout":{"split":{"direction":"horizontal","ratio":0.6,
                     "before":{"block":{"flavor":"kore.file.browser","panel_config":{"path":"/tmp"}}},
                     "after":{"block":{"flavor":"browser","panel_config":{"url":"http://127.0.0.1:9/"}}}}}}
                ]
            }"#,
        )
        .unwrap();
        validate_manifest(&m).unwrap();
        let plan = build_apply_plan(&m, &SessionId::new("session:s1"), true);
        assert_eq!(plan["ok"], true);
        assert_eq!(plan["dry_run"], true);
        assert_eq!(plan["action"], "workspace.apply");
        assert_eq!(plan["risk"], "R2");
        assert_eq!(plan["session_id"], "session:s1");
        assert_eq!(plan["window_count"], 2);
        assert_eq!(plan["block_count"], 3);
        assert_eq!(plan["verify"], true);
        let tabs = plan["tabs"].as_array().unwrap();
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0]["index"], 0);
        assert_eq!(tabs[0]["window_label"], "dev");
        assert_eq!(tabs[0]["blocks"][0]["flavor"], "terminal");
        assert_eq!(tabs[0]["blocks"][0]["label"], "shell");
        assert_eq!(tabs[0]["blocks"][0]["options"]["cwd"], "/tmp");
        assert_eq!(tabs[1]["window_label"], "preview");
        assert_eq!(tabs[1]["blocks"][0]["flavor"], "file");
        assert_eq!(tabs[1]["blocks"][0]["panel_config"]["path"], "/tmp");
        assert_eq!(tabs[1]["blocks"][1]["flavor"], "browser");
        assert_eq!(
            tabs[1]["blocks"][1]["panel_config"]["url"],
            "http://127.0.0.1:9/"
        );
    }

    #[test]
    fn workspace_verify_interpretation_and_summary_fail_on_bad_panel() {
        use crate::exit::{classify_error, EXIT_VERIFY};

        let ok_resp = json!({
            "ok": true,
            "block_id": "block:a",
            "verified": true,
            "verify": {
                "verified": true,
                "source": "daemon-state",
                "panel_kind": "terminal",
                "diagnostics": { "status": "running" },
                "hint": null
            }
        });
        let report = interpret_verify_response(&ok_resp);
        assert_eq!(report["verified"], true);
        assert_eq!(report["panel_kind"], "terminal");
        assert_eq!(report["diagnostics"]["status"], "running");

        let bad_resp = json!({
            "ok": true,
            "block_id": "block:b",
            "verified": false,
            "hint": "check that the path exists on this node",
            "verify": {
                "verified": false,
                "source": "server-probe",
                "panel_kind": "file",
                "diagnostics": { "path": "/nope", "exists": false },
                "hint": "check that the path exists on this node"
            }
        });
        let bad_report = interpret_verify_response(&bad_resp);
        assert_eq!(bad_report["verified"], false);
        assert_eq!(bad_report["panel_kind"], "file");
        assert_eq!(
            bad_report["hint"],
            "check that the path exists on this node"
        );
        assert_eq!(bad_report["diagnostics"]["exists"], false);

        // Top-level hint is lifted when the nested report omitted it.
        let top_hint = json!({
            "verified": false,
            "hint": "top-level hint",
            "verify": { "diagnostics": { "x": 1 } }
        });
        assert_eq!(
            interpret_verify_response(&top_hint)["hint"],
            "top-level hint"
        );

        let err: anyhow::Error = CliExitError::runtime("connect refused").into();
        let fail_report = verify_request_failure(&err);
        assert_eq!(fail_report["verified"], false);
        assert!(fail_report["diagnostics"]["error"]
            .as_str()
            .unwrap()
            .contains("connect refused"));

        let rows = vec![
            json!({
                "block_id": "block:a",
                "window_id": "window:w1",
                "verified": true,
                "verify": interpret_verify_response(&ok_resp),
            }),
            json!({
                "block_id": "block:b",
                "window_id": "window:w2",
                "verified": false,
                "verify": bad_report,
            }),
        ];
        let summary = summarize_verify(rows);
        assert_eq!(summary["ok"], false);
        assert_eq!(summary["total"], 2);
        assert_eq!(summary["verified"], 1);
        assert_eq!(summary["failed_count"], 1);
        assert_eq!(summary["failed"][0]["block_id"], "block:b");
        assert_eq!(summary["blocks"].as_array().unwrap().len(), 2);

        let all_ok = summarize_verify(vec![json!({
            "block_id": "block:a",
            "window_id": "window:w1",
            "verified": true,
            "verify": { "verified": true },
        })]);
        assert_eq!(all_ok["ok"], true);
        assert_eq!(all_ok["verified"], 1);
        assert_eq!(all_ok["failed_count"], 0);
        assert!(all_ok["failed"].as_array().unwrap().is_empty());

        let verify_err: anyhow::Error = CliExitError::verify("verify failed").into();
        assert_eq!(classify_error(&verify_err), EXIT_VERIFY);
    }
}
