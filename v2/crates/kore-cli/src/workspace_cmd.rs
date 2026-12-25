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
//! Every successful apply is recorded in an undo journal (`workspace-undo.json`)
//! so `kore workspace undo` can remove what it created.

use std::collections::HashMap;
use std::path::PathBuf;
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

fn undo_journal_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let t = xdg.trim();
        if !t.is_empty() {
            return PathBuf::from(t).join("kore").join("workspace-undo.json");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home)
        .join(".config")
        .join("kore")
        .join("workspace-undo.json")
}

fn load_journal() -> Vec<UndoEntry> {
    let path = undo_journal_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<UndoEntry>>(&raw).unwrap_or_default()
}

fn save_journal(entries: &[UndoEntry]) -> Result<()> {
    let path = undo_journal_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CliExitError::runtime(format!("create {}: {e}", parent.display())))?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(entries)?)
        .map_err(|e| CliExitError::runtime(format!("write {}: {e}", tmp.display())))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| CliExitError::runtime(format!("rename {}: {e}", path.display())))?;
    Ok(())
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
    if manifest.tabs.is_empty() {
        return Err(CliExitError::usage("manifest has no tabs").into());
    }
    let session_hint = args
        .session
        .as_deref()
        .or(manifest.session.as_deref());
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
        if args.json {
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

    // Record undo entry (bounded stack).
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

    let report = json!({
        "ok": true,
        "session_id": sid.0,
        "windows": created.iter().map(|w| json!({
            "window_id": w.window_id,
            "block_ids": w.block_ids,
        })).collect::<Vec<_>>(),
    });
    if args.json {
        print_json_pretty(&report)?;
    } else {
        println!("applied {} window(s) to session {}", created.len(), sid.0);
        for w in &created {
            println!("  {} ({} blocks)", w.window_id, w.block_ids.len());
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
    if args.json {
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
        "session_id": sid.0,
        "closed": closed,
        "residual": residual,
    });
    if args.json {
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
}
