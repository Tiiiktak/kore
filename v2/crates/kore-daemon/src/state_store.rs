//! Atomic `0600` JSON persistence for workbench state: labels, layout sync, config,
//! shares (SHA-256 hashed tokens), short-lived single-use QR pair codes, wview proxy tickets,
//! undo-close, activity records, paused hosts, peers, and bounded client telemetry.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use kore_proto::auth::{ct_eq, generate_token};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
const MAX_TELEMETRY_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SHARES: usize = 256;

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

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
pub struct ShareRecord {
    pub id: String,
    pub node_ip: String,
    pub name: String,
    pub scope: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub default_view: String,
    #[serde(default)]
    pub label: String,
    pub created_at: u64,
    pub expires_at: u64,
    #[serde(default)]
    pub token_hash: String,
}

impl ShareRecord {
    pub fn to_public_json(&self) -> Value {
        json!({
            "id": self.id,
            "node_ip": self.node_ip,
            "name": self.name,
            "scope": self.scope,
            "mode": self.mode,
            "default_view": self.default_view,
            "label": self.label,
            "created_at": self.created_at,
            "expires_at": self.expires_at,
        })
    }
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
    shares: Vec<ShareRecord>,
    pair_codes: HashMap<String, u64>,    // code -> expires_at
    wview_tickets: HashMap<String, u64>, // ticket -> expires_at
    undo_close: Vec<UndoCloseRecord>,
    activities: HashMap<String, ActivityRecord>,
    muted_sessions: HashSet<String>,
    paused_hosts: HashSet<String>,
    audio_enabled: bool,
    audio_codec: String,
    peers: Vec<PeerNodeConfig>,
    broker_seq: u64,
}

#[derive(Clone)]
pub struct WorkbenchStore {
    state_dir: PathBuf,
    telemetry_path: PathBuf,
    inner: Arc<Mutex<Inner>>,
}

fn default_agent_profiles() -> Value {
    json!([
        {
            "id": "shell",
            "label": "Terminal",
            "driver": "shell",
            "binary": "",
            "default_runtime": "native-pty",
            "default_view": "terminal",
            "extra_args": [],
            "env": {}
        },
        {
            "id": "claude",
            "label": "Claude Code",
            "driver": "claude",
            "binary": "claude",
            "default_runtime": "native-pty",
            "default_view": "terminal",
            "extra_args": [],
            "env": {}
        },
        {
            "id": "codex",
            "label": "Codex",
            "driver": "codex",
            "binary": "codex",
            "default_runtime": "native-pty",
            "default_view": "terminal",
            "extra_args": [],
            "env": {}
        },
        {
            "id": "agy",
            "label": "Antigravity",
            "driver": "agy",
            "binary": "agy",
            "default_runtime": "native-pty",
            "default_view": "terminal",
            "extra_args": [],
            "env": {}
        }
    ])
}

impl WorkbenchStore {
    pub fn open(runtime_dir: &Path) -> Self {
        let state_dir = runtime_dir.join("state");
        let _ = fs::create_dir_all(&state_dir);
        let _ = fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700));
        let telemetry_path = runtime_dir.join("telemetry.jsonl");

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
                "remote_access": {
                    "mode": "custom_url",
                    "custom_url": "",
                    "ssh_target": "",
                    "ssh_port": 22,
                    "ssh_remote_bind": "127.0.0.1",
                    "ssh_remote_port": 8298,
                    "ssh_identity_file": "",
                    "ssh_public_url": "",
                    "auto_start": false
                }
            })
        });
        // Ensure agent_profiles defaults to native-pty/terminal when empty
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
        let shares: Vec<ShareRecord> =
            read_json(&state_dir.join("shares.json")).unwrap_or_default();
        let peers: Vec<PeerNodeConfig> =
            read_json(&state_dir.join("peers.json")).unwrap_or_default();

        Self {
            state_dir,
            telemetry_path,
            inner: Arc::new(Mutex::new(Inner {
                labels,
                layouts,
                config,
                shares,
                pair_codes: HashMap::new(),
                wview_tickets: HashMap::new(),
                undo_close: Vec::new(),
                activities: HashMap::new(),
                muted_sessions: HashSet::new(),
                paused_hosts: HashSet::new(),
                audio_enabled: false,
                audio_codec: "pcm16k_mono".into(),
                peers,
                broker_seq: 1,
            })),
        }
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
            LayoutRecord {
                revision: rev,
                payload,
            },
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

    pub fn list_shares(&self, node_ip: &str, name: &str) -> Vec<Value> {
        let now = unix_now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.shares.retain(|s| s.expires_at > now);
        g.shares
            .iter()
            .filter(|s| {
                (node_ip.is_empty() || s.node_ip == node_ip) && (name.is_empty() || s.name == name)
            })
            .map(ShareRecord::to_public_json)
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_share(
        &self,
        node_ip: String,
        name: String,
        scope: String,
        ttl_s: u64,
        label: String,
        mode: String,
        default_view: String,
    ) -> (ShareRecord, String) {
        let now = unix_now();
        let raw_token = generate_token();
        let rec = ShareRecord {
            id: format!("sh_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
            node_ip,
            name,
            scope,
            mode,
            default_view,
            label,
            created_at: now,
            expires_at: now + ttl_s.clamp(60, 30 * 86400),
            token_hash: sha256_hex(&raw_token),
        };
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.shares.retain(|s| s.expires_at > now);
        if g.shares.len() >= MAX_SHARES {
            g.shares.remove(0);
        }
        g.shares.push(rec.clone());
        let _ = write_json_atomic(&self.state_dir.join("shares.json"), &g.shares);
        (rec, raw_token)
    }

    pub fn verify_share_token(&self, raw_token: &str) -> Option<ShareRecord> {
        if raw_token.trim().is_empty() {
            return None;
        }
        let now = unix_now();
        let digest = sha256_hex(raw_token.trim());
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.shares
            .iter()
            .find(|s| s.expires_at > now && !s.token_hash.is_empty() && ct_eq(&s.token_hash, &digest))
            .cloned()
    }

    pub fn revoke_share(&self, id: &str) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let before = g.shares.len();
        g.shares.retain(|s| s.id != id);
        let changed = g.shares.len() != before;
        if changed {
            let _ = write_json_atomic(&self.state_dir.join("shares.json"), &g.shares);
        }
        changed
    }

    pub fn create_pair_code(&self, ttl_s: u64) -> (String, u64) {
        let now = unix_now();
        let exp = now + ttl_s.clamp(60, 3600);
        let code: String = generate_token().chars().take(16).collect();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pair_codes.retain(|_, &mut e| e > now);
        if g.pair_codes.len() >= 64 {
            g.pair_codes.clear();
        }
        g.pair_codes.insert(code.clone(), exp);
        (code, exp)
    }

    pub fn redeem_pair_code(&self, code: &str) -> bool {
        let now = unix_now();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pair_codes.retain(|_, &mut e| e > now);
        g.pair_codes.remove(code.trim()).is_some()
    }

    pub fn mint_wview_ticket(&self) -> (String, u64) {
        let now = unix_now();
        let exp = now + 3600;
        let ticket: String = generate_token().chars().take(24).collect();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.wview_tickets.retain(|_, &mut e| e > now);
        if g.wview_tickets.len() >= 128 {
            g.wview_tickets.clear();
        }
        g.wview_tickets.insert(ticket.clone(), exp);
        (ticket, exp)
    }

    pub fn verify_wview_ticket(&self, ticket: &str) -> bool {
        let now = unix_now();
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.wview_tickets.get(ticket).is_some_and(|&exp| exp > now)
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

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_json_atomic<T: Serialize>(path: &Path, val: &T) -> std::io::Result<()> {
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    let data = serde_json::to_vec_pretty(val).map_err(std::io::Error::other)?;
    let res = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&data)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}
