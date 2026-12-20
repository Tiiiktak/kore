//! Daemon-wide `kore.toml` configuration loader, keymap resolver, server/config action registry,
//! per-client declared action store (for `client.inspect`), and per-client script store
//! (`client.keymap`, `client.action`, `client.key`, `client.set_script`, `server.config_reload`).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kore_proto::object_model::{ClientActionInfo, ClientId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub keys: Vec<String>,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyRemoval {
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyLayer {
    pub name: String,
    #[serde(default)]
    pub bindings: Vec<KeyBinding>,
    #[serde(default)]
    pub removals: Vec<KeyRemoval>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfiguredAction {
    pub name: String,
    pub title: String,
    pub description: Option<String>,
    pub category: Option<String>,
    pub keywords: Option<String>,
    pub source: String,
    /// Optional client actions to queue when invoked.
    pub client_actions: Vec<Value>,
    /// Optional delegated block/control action name.
    pub delegate: Option<String>,
    pub args: Option<Value>,
}

impl ConfiguredAction {
    pub fn to_action_info(&self) -> ClientActionInfo {
        ClientActionInfo {
            name: self.name.clone(),
            kind: Some("lua".into()),
            title: Some(self.title.clone()),
            description: self.description.clone(),
            category: self.category.clone().or_else(|| Some("Actions".into())),
            keywords: self.keywords.clone(),
            args: None,
            repeats: None,
            source: Some(self.source.clone()),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClientScriptEntry {
    pub name: String,
    pub source: String,
    pub bindings: Vec<KeyBinding>,
}

struct KeymapInner {
    config_path: PathBuf,
    config_hash: String,
    config_bindings: Vec<KeyBinding>,
    config_actions: BTreeMap<String, ConfiguredAction>,
    config_diagnostics: Vec<Value>,
    client_actions: HashMap<ClientId, Vec<ClientActionInfo>>,
    client_scripts: HashMap<ClientId, Vec<ClientScriptEntry>>,
}

#[derive(Clone)]
pub struct KeymapStore {
    inner: Arc<Mutex<KeymapInner>>,
}

impl KeymapStore {
    pub fn open(runtime_dir: &Path) -> Self {
        let config_path = resolve_kore_toml_path(runtime_dir);
        let (bindings, actions, diagnostics, hash) = load_kore_toml(&config_path);
        Self {
            inner: Arc::new(Mutex::new(KeymapInner {
                config_path,
                config_hash: hash,
                config_bindings: bindings,
                config_actions: actions,
                config_diagnostics: diagnostics,
                client_actions: HashMap::new(),
                client_scripts: HashMap::new(),
            })),
        }
    }

    pub fn config_hash(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config_hash
            .clone()
    }

    /// Reload `kore.toml` from disk. Returns `(diagnostics, config_hash, changed)`.
    pub fn reload_from_disk(&self) -> (Vec<Value>, String, bool) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (bindings, actions, diagnostics, hash) = load_kore_toml(&g.config_path);
        let changed = hash != g.config_hash;
        g.config_bindings = bindings;
        g.config_actions = actions;
        g.config_diagnostics = diagnostics.clone();
        g.config_hash = hash.clone();
        (diagnostics, hash, changed)
    }

    /// Store the client's declared actions (for `client.inspect`).
    pub fn set_client_actions(&self, client_id: &ClientId, actions: Vec<ClientActionInfo>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.client_actions.insert(client_id.clone(), actions);
    }

    /// Read the client's declared actions (for `client.inspect`).
    pub fn get_client_actions(&self, client_id: &ClientId) -> Vec<ClientActionInfo> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .client_actions
            .get(client_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Remove per-client state on disconnect/expiry.
    pub fn remove_client(&self, client_id: &ClientId) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.client_actions.remove(client_id);
        g.client_scripts.remove(client_id);
    }

    /// Replace a client's loaded scripts (`client.set_script`).
    pub fn set_client_scripts(
        &self,
        client_id: &ClientId,
        scripts: Vec<(String, String)>,
    ) -> (Vec<KeyBinding>, Vec<Value>) {
        let mut entries = Vec::with_capacity(scripts.len());
        let mut all_bindings = Vec::new();
        let mut diagnostics = Vec::new();
        for (idx, (name, source)) in scripts.into_iter().enumerate() {
            let label = if name.trim().is_empty() {
                format!("script:{idx}")
            } else {
                name.trim().to_string()
            };
            let (parsed_bindings, diags) = parse_script_bindings(&label, &source);
            all_bindings.extend(parsed_bindings.clone());
            diagnostics.extend(diags);
            entries.push(ClientScriptEntry {
                name: label,
                source,
                bindings: parsed_bindings,
            });
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.client_scripts.insert(client_id.clone(), entries);
        (all_bindings, diagnostics)
    }

    /// Look up a configured action defined in `kore.toml`.
    pub fn get_configured_action(&self, name: &str) -> Option<ConfiguredAction> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config_actions
            .get(name)
            .cloned()
    }

    /// Resolve a `client.keymap` request by layering `defaults` -> `kore.toml` -> client scripts -> `overrides`.
    pub fn resolve_keymap(
        &self,
        client_id: Option<&ClientId>,
        declared_actions: Option<Vec<ClientActionInfo>>,
        server_actions_mode: &str,
        defaults: Vec<KeyLayer>,
        overrides: Vec<KeyLayer>,
        block_actions: Vec<ClientActionInfo>,
    ) -> Value {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(cid), Some(acts)) = (client_id, declared_actions) {
            g.client_actions.insert(cid.clone(), acts);
        }

        let mut resolved: Vec<KeyBinding> = Vec::new();
        let mut diagnostics: Vec<Value> = g.config_diagnostics.clone();

        let apply_layer = |target: &mut Vec<KeyBinding>, layer: KeyLayer| {
            for rem in &layer.removals {
                if rem.keys.is_empty() {
                    if let Some(ref m) = rem.mode {
                        target.retain(|b| b.mode.as_deref() != Some(m.as_str()));
                    }
                    continue;
                }
                target.retain(|b| {
                    let same_keys = b.keys == rem.keys;
                    let same_mode = b.mode == rem.mode;
                    let same_action = rem
                        .action
                        .as_deref()
                        .is_none_or(|a| a == b.action.as_str());
                    !(same_keys && same_mode && same_action)
                });
            }
            for mut b in layer.bindings {
                b.source = Some(layer.name.clone());
                target.push(b);
            }
        };

        for layer in defaults {
            apply_layer(&mut resolved, layer);
        }
        // Layer `kore.toml` bindings above defaults.
        for b in &g.config_bindings {
            resolved.push(b.clone());
        }
        // Layer client scripts above `kore.toml`.
        if let Some(cid) = client_id {
            if let Some(scripts) = g.client_scripts.get(cid) {
                for sc in scripts {
                    for b in &sc.bindings {
                        resolved.push(b.clone());
                    }
                }
            }
        }
        // Layer user overrides highest.
        for layer in overrides {
            for b in &layer.bindings {
                if b.keys.is_empty() {
                    diagnostics.push(json!({
                        "severity": "warning",
                        "source": layer.name,
                        "message": "override binding has empty keys",
                        "action": b.action,
                    }));
                }
            }
            apply_layer(&mut resolved, layer);
        }

        // Highest-priority bindings come first in Rex output order.
        resolved.reverse();

        let mut server_actions: Vec<ClientActionInfo> = Vec::new();
        if server_actions_mode != "none" {
            for act in g.config_actions.values() {
                server_actions.push(act.to_action_info());
            }
            if server_actions_mode != "configured" {
                server_actions.extend(block_actions);
            }
        }

        let mut out = serde_json::Map::new();
        out.insert("bindings".into(), json!(resolved));
        out.insert("diagnostics".into(), json!(diagnostics));
        if !server_actions.is_empty() {
            out.insert("actions".into(), json!(server_actions));
        }
        out.insert("modes".into(), json!([]));
        Value::Object(out)
    }

    /// Find the highest-priority binding in client scripts or `kore.toml` matching `sequence`.
    pub fn find_key_binding(&self, client_id: Option<&ClientId>, sequence: &[String]) -> Option<KeyBinding> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let norm_seq: Vec<String> = sequence.iter().map(|s| s.to_ascii_lowercase()).collect();
        if let Some(cid) = client_id {
            if let Some(scripts) = g.client_scripts.get(cid) {
                for sc in scripts.iter().rev() {
                    for b in sc.bindings.iter().rev() {
                        let bk: Vec<String> = b.keys.iter().map(|s| s.to_ascii_lowercase()).collect();
                        if bk == norm_seq {
                            return Some(b.clone());
                        }
                    }
                }
            }
        }
        for b in g.config_bindings.iter().rev() {
            let bk: Vec<String> = b.keys.iter().map(|s| s.to_ascii_lowercase()).collect();
            if bk == norm_seq {
                return Some(b.clone());
            }
        }
        None
    }
}

fn resolve_kore_toml_path(runtime_dir: &Path) -> PathBuf {
    let local = runtime_dir.join("kore.toml");
    if local.exists() {
        return local;
    }
    if let Ok(home) = std::env::var("HOME") {
        let cfg = PathBuf::from(home).join(".config").join("kore").join("kore.toml");
        if cfg.exists() {
            return cfg;
        }
    }
    local
}

/// Lightweight zero-dependency `kore.toml` parser supporting `[keymap]` (`"ctrl+k" = "action"`)
/// and `[actions.<name>]` (`title = "..."`, `description = "..."`, `delegate = "..."`).
fn load_kore_toml(path: &Path) -> (Vec<KeyBinding>, BTreeMap<String, ConfiguredAction>, Vec<Value>, String) {
    let Ok(raw) = fs::read_to_string(path) else {
        return (Vec::new(), BTreeMap::new(), Vec::new(), String::new());
    };
    let digest = Sha256::digest(raw.as_bytes());
    let hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();

    let mut bindings = Vec::new();
    let mut actions: BTreeMap<String, ConfiguredAction> = BTreeMap::new();
    let mut diagnostics = Vec::new();
    let mut section = String::new();
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("kore.toml");

    for (idx, raw_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            if let Some(act_name) = section.strip_prefix("actions.") {
                let name = act_name.trim().to_string();
                if !name.is_empty() {
                    actions.entry(name.clone()).or_insert_with(|| ConfiguredAction {
                        name: name.clone(),
                        title: name,
                        description: None,
                        category: Some("Actions".into()),
                        keywords: None,
                        source: format!("{fname}:{line_no}"),
                        client_actions: Vec::new(),
                        delegate: None,
                        args: None,
                    });
                }
            }
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('=') else {
            diagnostics.push(json!({
                "severity": "warning",
                "source": format!("{fname}:{line_no}"),
                "message": format!("could not parse line {line_no} in {fname}"),
            }));
            continue;
        };
        let key = unquote_toml_str(lhs.trim());
        let val = unquote_toml_str(rhs.trim());
        if section == "keymap" || section == "keys" || section == "bindings" {
            let seq: Vec<String> = key.split_whitespace().map(ToString::to_string).collect();
            if !seq.is_empty() && !val.is_empty() {
                bindings.push(KeyBinding {
                    keys: seq,
                    action: val,
                    args: None,
                    source: Some(format!("{fname}:{line_no}")),
                    mode: None,
                });
            }
        } else if let Some(act_name) = section.strip_prefix("actions.") {
            if let Some(act) = actions.get_mut(act_name.trim()) {
                match key.as_str() {
                    "title" => act.title = val,
                    "description" => act.description = Some(val),
                    "category" => act.category = Some(val),
                    "keywords" => act.keywords = Some(val),
                    "delegate" | "action" => act.delegate = Some(val),
                    "queue" => act.client_actions.push(json!({ "action": val })),
                    "args" => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&val) {
                            act.args = Some(parsed);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    (bindings, actions, diagnostics, hash)
}

fn unquote_toml_str(s: &str) -> String {
    let t = s.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// Extract declarative `bind("ctrl+k", "action")` or `key = action` bindings from client scripts.
fn parse_script_bindings(label: &str, source: &str) -> (Vec<KeyBinding>, Vec<Value>) {
    let mut bindings = Vec::new();
    let diagnostics = Vec::new();
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with("--") || trimmed.starts_with('#') {
            continue;
        }
        // Match `rex.bind("ctrl+k", "action")` or `bind("ctrl+k", "action")`
        if let Some(pos) = trimmed.find("bind(") {
            let after = &trimmed[pos + 5..];
            if let Some(end) = after.rfind(')') {
                let inner = &after[..end];
                let parts: Vec<String> = inner
                    .split(',')
                    .map(|p| unquote_toml_str(p.trim()))
                    .filter(|s| !s.is_empty())
                    .collect();
                if parts.len() >= 2 {
                    let seq: Vec<String> = parts[0].split_whitespace().map(ToString::to_string).collect();
                    if !seq.is_empty() {
                        bindings.push(KeyBinding {
                            keys: seq,
                            action: parts[1].clone(),
                            args: None,
                            source: Some(format!("{label}:{line_no}")),
                            mode: None,
                        });
                    }
                }
            }
        }
    }
    (bindings, diagnostics)
}
