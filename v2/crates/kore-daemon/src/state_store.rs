//! Atomic `0600` JSON persistence for workbench state: labels, layout sync, config,
//! undo-close, activity records, notification history ring, paused hosts, peers, and telemetry.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub use crate::share_store::{unix_now, ShareRecord, ShareStore};
use crate::share_store::{read_json, write_json_atomic};

const MAX_TELEMETRY_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NOTIFY_HISTORY: usize = 100;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LabelsState {
    #[serde(default)]
    pub nodes: HashMap<String, LabelEntry>,
    #[serde(default)]
    pub sessions: HashMap<String, LabelEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LabelEntry {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub icon: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LayoutRecord {
    pub revision: u64,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoCloseRecord {
    pub undo_id: String,
    pub node_ip: String,
    pub name: String,
    #[serde(default)]
    pub entity_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub cwd: String,
    pub closed_at: u64,
    pub expires_at: u64,
    pub undoable_for_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityRecord {
    pub session_key: String,
    pub node_ip: String,
    pub name: String,
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub progress: Option<f64>,
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub msg: String,
    pub priority: i32,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyHistoryEntry {
    pub id: String,
    pub channel_id: String,
    pub channel_type: String,
    pub event: String,
    pub title: String,
    pub body: String,
    pub ok: bool,
    pub status_code: u16,
    #[serde(default)]
    pub error: String,
    pub ts: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerNodeConfig {
    pub node_ip: String,
    pub base_url: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub label: String,
}

struct Inner {
    labels: LabelsState,
    layouts: HashMap<String, LayoutRecord>,
    config: Value,
    undo_close: Vec<UndoCloseRecord>,
    activities: HashMap<String, ActivityRecord>,
    muted_sessions: HashSet<String>,
    paused_hosts: HashSet<String>,
    audio_enabled: bool,
    audio_codec: String,
    peers: Vec<PeerNodeConfig>,
    notify_history: VecDeque<NotifyHistoryEntry>,
    broker_seq: u64,
}

#[derive(Clone)]
pub struct WorkbenchStore {
    state_dir: PathBuf,
    telemetry_path: PathBuf,
    layout_tree_path: PathBuf,
    pub shares: ShareStore,
    inner: Arc<Mutex<Inner>>,
}

fn default_agent_profiles() -> Value {
    json!([
        { "id": "shell", "label": "Terminal", "driver": "shell", "binary": "", "default_runtime": "native-pty", "default_view": "terminal", "extra_args": [], "env": {} },
        { "id": "claude", "label": "Claude Code", "driver": "claude", "binary": "claude", "default_runtime": "native-pty", "default_view": "terminal", "extra_args": [], "env": {} },
        { "id": "codex", "label": "Codex", "driver": "codex", "binary": "codex", "default_runtime": "native-pty", "default_view": "terminal", "extra_args": [], "env": {} },
        { "id": "agy", "label": "Antigravity", "driver": "agy", "binary": "agy", "default_runtime": "native-pty", "default_view": "terminal", "extra_args": [], "env": {} }
    ])
}

impl WorkbenchStore {
    pub fn open(runtime_dir: &Path) -> Self {
        let state_dir = runtime_dir.join("state");
        let _ = fs::create_dir_all(&state_dir);
        let _ = fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700));
        let telemetry_path = runtime_dir.join("telemetry.jsonl");
        let shares = ShareStore::open(&state_dir);

        let labels: LabelsState = read_json(&state_dir.join("labels.json")).unwrap_or_default();
        let layouts: HashMap<String, LayoutRecord> =
            read_json(&state_dir.join("layouts.json")).unwrap_or_default();
        let mut config: Value = read_json(&state_dir.join("config.json")).unwrap_or_else(|| {
            json!({
                "upgrade_proxy": "",
                "no_proxy": "",
                "sysinfo_gpu": "1",
                "agent_profiles": default_agent_profiles(),
                "notifications": {
                    "enabled": false,
                    "events": { "waiting": true, "done": true, "error": true },
                    "cooldown_s": 60,
                    "quiet_hours": "",
                    "external_url": "",
                    "channels": []
                },
                "remote": {
                    "relay_url": "",
                    "relay_token": "",
                    "auto_start": false
                },
                "remote_access": {
                    "mode": "relay",
                    "custom_url": "",
                    "relay_url": "",
                    "relay_token": "",
                    "auto_start": false
                }
            })
        });
        if config
            .get("agent_profiles")
            .and_then(|v| v.as_array())
            .map(|a| a.is_empty())
            .unwrap_or(true)
        {
            if let Some(obj) = config.as_object_mut() {
                obj.insert("agent_profiles".into(), default_agent_profiles());
            }
        }
        let peers: Vec<PeerNodeConfig> =
            read_json(&state_dir.join("peers.json")).unwrap_or_default();

        Self {
            state_dir: state_dir.clone(),
            telemetry_path,
            layout_tree_path: state_dir.join("layout_tree.json"),
            shares,
            inner: Arc::new(Mutex::new(Inner {
                labels,
                layouts,
                config,
                undo_close: Vec::new(),
                activities: HashMap::new(),
                muted_sessions: HashSet::new(),
                paused_hosts: HashSet::new(),
                audio_enabled: false,
                audio_codec: "pcm16k_mono".into(),
                peers,
                notify_history: VecDeque::with_capacity(MAX_NOTIFY_HISTORY),
                broker_seq: 1,
            })),
        }
    }

    pub fn layout_tree_path(&self) -> PathBuf {
        self.layout_tree_path.clone()
    }

    pub fn save_layout_tree<T: Serialize>(&self, tree: &T) {
        let _ = write_json_atomic(&self.layout_tree_path, tree);
    }

    pub fn next_seq(&self) -> u64 {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.broker_seq += 1;
        g.broker_seq
    }

    pub fn labels(&self) -> LabelsState {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).labels.clone()
    }

    pub fn set_label(&self, kind: &str, key: &str, name: &str, icon: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let target = if kind == "node" {
            &mut g.labels.nodes
        } else {
            &mut g.labels.sessions
        };
        if name.trim().is_empty() && icon.trim().is_empty() {
            target.remove(key);
        } else if target.len() < 1024 {
            target.insert(
                key.to_string(),
                LabelEntry {
                    name: name.trim().to_string(),
                    icon: icon.trim().to_string(),
                },
            );
        }
        let _ = write_json_atomic(&self.state_dir.join("labels.json"), &g.labels);
    }

    pub fn get_layout(&self, profile: &str) -> (u64, Option<Value>) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match g.layouts.get(profile) {
            Some(r) => (r.revision, Some(r.payload.clone())),
            None => (0, None),
        }
    }

    pub fn save_layout(&self, profile: &str, payload: Value) -> u64 {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.layouts.len() >= 32 && !g.layouts.contains_key(profile) {
            return 0;
        }
        let rev = g.layouts.get(profile).map(|r| r.revision + 1).unwrap_or(1);
        g.layouts.insert(
            profile.to_string(),
            LayoutRecord { revision: rev, payload },
        );
        let _ = write_json_atomic(&self.state_dir.join("layouts.json"), &g.layouts);
        rev
    }

    pub fn get_config(&self) -> Value {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).config.clone()
    }

    pub fn patch_config(&self, patch: Value) -> Value {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(dst), Some(src)) = (g.config.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        let _ = write_json_atomic(&self.state_dir.join("config.json"), &g.config);
        g.config.clone()
    }

    pub fn list_undo_close(&self) -> Vec<UndoCloseRecord> {
        let now = unix_now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.undo_close.retain(|e| e.expires_at > now);
        g.undo_close.clone()
    }

    pub fn push_undo_close(&self, rec: UndoCloseRecord) {
        let now = unix_now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.undo_close.retain(|e| e.expires_at > now && e.undo_id != rec.undo_id);
        if g.undo_close.len() >= 64 {
            g.undo_close.remove(0);
        }
        g.undo_close.push(rec);
    }

    pub fn take_undo_close(&self, undo_id: &str) -> Option<UndoCloseRecord> {
        let now = unix_now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.undo_close.retain(|e| e.expires_at > now);
        let idx = g.undo_close.iter().position(|e| e.undo_id == undo_id)?;
        Some(g.undo_close.remove(idx))
    }

    pub fn list_activities(&self) -> Vec<ActivityRecord> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .activities
            .values()
            .cloned()
            .collect()
    }

    /// Upsert or clear the aggregated OSC 7501 `ActivityRecord` for a block.
    ///
    /// Priority follows Rex's severity order: `error (4) > blocked (3) > working (2) > done (1)`.
    /// Returns `Some(record)` when an active record was stored, or `None` when cleared/muted.
    pub fn upsert_program_activity(
        &self,
        node_ip: &str,
        block_name: &str,
        state: &kore_proto::terminal_event::ProgramStatusState,
    ) -> Option<ActivityRecord> {
        let session_key = format!("{node_ip}/{block_name}");
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let priority = match state.activity.as_str() {
            "error" => 4,
            "blocked" => 3,
            "working" => 2,
            "done" => 1,
            _ => {
                g.activities.remove(&session_key);
                return None;
            }
        };
        if g.muted_sessions.contains(&session_key) {
            return None;
        }
        if g.activities.len() >= 256 && !g.activities.contains_key(&session_key) {
            return None;
        }
        let chosen = state
            .records
            .iter()
            .find(|r| !state.focused_record_id.is_empty() && r.id == state.focused_record_id)
            .or_else(|| state.records.iter().rev().find(|r| r.state == state.activity))
            .or_else(|| state.records.last());
        let now = unix_now();
        let rec = ActivityRecord {
            session_key: session_key.clone(),
            node_ip: node_ip.to_string(),
            name: block_name.to_string(),
            id: chosen
                .map(|r| r.id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("act_{now}")),
            state: state.activity.clone(),
            kind: chosen.map(|r| r.kind.clone()).unwrap_or_default(),
            progress: chosen.and_then(|r| (r.progress >= 0).then_some(r.progress as f64)),
            app: chosen.map(|r| r.app.clone()).unwrap_or_default(),
            title: chosen.map(|r| r.title.clone()).unwrap_or_default(),
            msg: chosen.map(|r| r.message.clone()).unwrap_or_default(),
            priority,
            updated_at: chosen
                .map(|r| r.updated_at)
                .filter(|&ts| ts > 0)
                .unwrap_or(now),
        };
        g.activities.insert(session_key, rec.clone());
        Some(rec)
    }

    pub fn remove_activity_for_block(&self, node_ip: &str, block_name: &str) -> bool {
        let session_key = format!("{node_ip}/{block_name}");
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .activities
            .remove(&session_key)
            .is_some()
    }

    pub fn mutate_activity(&self, action: &str, session_key: &str, unread: Option<bool>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match action {
            "clear" | "ack" => {
                g.activities.remove(session_key);
            }
            "mute" => {
                g.muted_sessions.insert(session_key.to_string());
            }
            "unmute" => {
                g.muted_sessions.remove(session_key);
            }
            "mark_unread" => {
                if unread == Some(false) {
                    g.activities.remove(session_key);
                    return;
                }
                if g.muted_sessions.contains(session_key) || g.activities.len() >= 256 {
                    return;
                }
                let parts: Vec<&str> = session_key.splitn(2, '/').collect();
                let (node_ip, name) = if parts.len() == 2 {
                    (parts[0].to_string(), parts[1].to_string())
                } else {
                    (String::new(), session_key.to_string())
                };
                g.activities.insert(
                    session_key.to_string(),
                    ActivityRecord {
                        session_key: session_key.to_string(),
                        node_ip,
                        name,
                        id: format!("act_{}", unix_now()),
                        state: "done".into(),
                        kind: String::new(),
                        progress: None,
                        app: "kore".into(),
                        title: "Unread".into(),
                        msg: String::new(),
                        priority: 1,
                        updated_at: unix_now(),
                    },
                );
            }
            _ => {}
        }
    }

    pub fn push_notify_history(&self, entry: NotifyHistoryEntry) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.notify_history.len() >= MAX_NOTIFY_HISTORY {
            g.notify_history.pop_front();
        }
        g.notify_history.push_back(entry);
    }

    pub fn list_notify_history(&self) -> Vec<NotifyHistoryEntry> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .notify_history
            .iter()
            .cloned()
            .collect()
    }

    pub fn set_host_paused(&self, node_ip: &str, paused: bool) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if paused {
            g.paused_hosts.insert(node_ip.to_string());
        } else {
            g.paused_hosts.remove(node_ip);
        }
        paused
    }

    pub fn audio_state(&self) -> (bool, String) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.audio_enabled, g.audio_codec.clone())
    }

    pub fn set_audio_state(&self, enabled: bool, codec: Option<String>) -> (bool, String) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.audio_enabled = enabled;
        if let Some(c) = codec.filter(|s| !s.trim().is_empty()) {
            g.audio_codec = c;
        }
        (g.audio_enabled, g.audio_codec.clone())
    }

    pub fn list_peers(&self) -> Vec<PeerNodeConfig> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).peers.clone()
    }

    pub fn save_peer(&self, peer: PeerNodeConfig) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.peers.retain(|p| p.node_ip != peer.node_ip);
        g.peers.push(peer);
        let _ = write_json_atomic(&self.state_dir.join("peers.json"), &g.peers);
    }

    pub fn remove_peer(&self, node_ip: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.peers.retain(|p| p.node_ip != node_ip);
        let _ = write_json_atomic(&self.state_dir.join("peers.json"), &g.peers);
    }

    pub fn append_telemetry(&self, events: &[Value]) -> usize {
        if let Ok(meta) = fs::metadata(&self.telemetry_path) {
            if meta.len() > MAX_TELEMETRY_FILE_BYTES {
                let rotated = self.telemetry_path.with_extension("jsonl.prev");
                let _ = fs::rename(&self.telemetry_path, &rotated);
            }
        }
        let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.telemetry_path)
        else {
            return 0;
        };
        let mut n = 0;
        for ev in events.iter().take(128) {
            if let Ok(line) = serde_json::to_string(ev) {
                if line.len() <= 16_384 && writeln!(f, "{line}").is_ok() {
                    n += 1;
                }
            }
        }
        n
    }

    pub fn tail_telemetry(&self, limit: usize) -> Vec<Value> {
        let Ok(mut f) = fs::File::open(&self.telemetry_path) else {
            return Vec::new();
        };
        let size = f.metadata().map(|m| m.len()).unwrap_or(0);
        let tail_bytes = size.min(512 * 1024);
        if size > tail_bytes {
            let _ = f.seek(SeekFrom::Start(size - tail_bytes));
        }
        let mut buf = String::new();
        if f.read_to_string(&mut buf).is_err() {
            return Vec::new();
        }
        let lines: Vec<&str> = buf.lines().collect();
        let start = lines.len().saturating_sub(limit.clamp(1, 500));
        lines[start..]
            .iter()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect()
    }
}
