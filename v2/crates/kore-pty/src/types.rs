//! Shared types, constants, and pure helpers for `PtyManager`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use kore_proto::model::{mode_bits, BlockInfo, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::terminal_event::{
    ProgramStatusState, RexProgramStatusRecord, TerminalMetadataEvent,
};
use kore_vt::VtEngine;
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc};

use crate::osc7577::{Osc7577Scanner, ProgramResumeSummary};

pub(crate) const DEFAULT_RING_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const DEFAULT_SCROLLBACK_LINES: usize = 10_000;
pub(crate) const RESIZE_LEASE_TTL: Duration = Duration::from_secs(30);
pub(crate) const SHIM_INPUT_CHUNK: usize = 64 * 1024;

/// Live event broadcast to attached clients for a single block.
#[derive(Debug, Clone)]
pub enum BlockEvent {
    Data {
        seq: u64,
        bytes: Bytes,
    },
    Metadata {
        seq: u64,
        event: TerminalMetadataEvent,
    },
    Resized {
        size: PaneSize,
    },
    Exited {
        exit_code: i32,
        seq: u64,
    },
    Woken {
        block: Box<BlockInfo>,
    },
}

/// Server-wide block status / notification event broadcast regardless of whether
/// any client is currently attached to that specific pane.
#[derive(Debug, Clone)]
pub enum GlobalBlockEvent {
    ProgramStatusChanged {
        block_id: String,
        block_name: String,
        id: String,
        record: RexProgramStatusRecord,
        reason: &'static str,
        state: ProgramStatusState,
    },
    ProgramStatusRemoved {
        block_id: String,
        block_name: String,
        ids: Vec<String>,
        reason: &'static str,
        state: ProgramStatusState,
    },
    Notification {
        block_id: String,
        block_name: String,
        source: String,
        title: String,
        body: String,
    },
    ProgramResumeChanged {
        block_id: String,
        block_name: String,
        records: Vec<ProgramResumeSummary>,
    },
}

/// Result of attaching to a block: immediate viewport-first snapshot + optional delta + live stream.
pub struct BlockAttach {
    pub block: BlockInfo,
    /// Present when client cannot delta-resume (`since_seq == 0` or evicted).
    pub viewport: Option<ViewportSnapshot>,
    /// Present when client delta-resumes cleanly from `since_seq` with zero wipe!
    pub resume_delta: Option<(u64, Bytes)>,
    /// True when `since_seq > 0` could not be resumed from the retained byte ring
    /// (evicted, or ahead of the daemon's current head after a restart) and fell
    /// back to a fresh viewport snapshot. The client must discard stale terminal
    /// state when it receives the snapshot following this gap signal.
    pub had_gap: bool,
    pub rx: broadcast::Receiver<BlockEvent>,
}

#[derive(Debug, Clone, Default)]
pub struct CreateBlockOpts {
    /// Optional caller-minted block ID (`block:<uuid>`). When supplied,
    /// `PtyManager::create_block` validates it via `parse_full_id` and rejects
    /// duplicates instead of minting a fresh ID.
    pub block_id: Option<String>,
    /// `node_id` of the home daemon whose `object_model.json` owns this block.
    /// Persisted in shim metadata and checkpoint meta for boot step 4/5.
    pub home_node_id: Option<String>,
    pub name: Option<String>,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub command: Option<Vec<String>>,
    pub size: Option<PaneSize>,
    pub env: Vec<(String, String)>,
    pub ephemeral: bool,
}

pub(crate) enum ShimCmd {
    Input(Bytes),
    Resize(PaneSize),
    KillAndExit(u32),
    AckExit,
    Detach,
}

pub(crate) struct ResizeLease {
    pub(crate) owner: String,
    pub(crate) expires_at: Instant,
}

#[derive(Debug, Clone)]
pub(crate) struct ServerEnv {
    pub(crate) server_url: String,
    pub(crate) host_id: String,
}

pub(crate) struct ManagedBlock {
    pub(crate) info: BlockInfo,
    pub(crate) command: Vec<String>,
    pub(crate) sock_path: PathBuf,
    pub(crate) vt: Box<dyn VtEngine>,
    pub(crate) ring: crate::ring::ByteRing,
    pub(crate) tx: broadcast::Sender<BlockEvent>,
    pub(crate) cmd_tx: Option<mpsc::UnboundedSender<ShimCmd>>,
    pub(crate) lease: Option<ResizeLease>,
    pub(crate) fg_pgid: u32,
    pub(crate) shim_mode_bits: u8,
    pub(crate) waking: bool,
    pub(crate) last_output_at: Option<Instant>,
    pub(crate) resume_token: String,
    pub(crate) home_node_id: Option<String>,
    pub(crate) program_status: ProgramStatusState,
    pub(crate) osc7577: Osc7577Scanner,
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) fn sock_path_for(runtime_dir: &Path, block_id: &str) -> PathBuf {
    let digest = Sha256::digest(block_id.as_bytes());
    let h: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    runtime_dir.join("s").join(format!("{h}.sock"))
}

pub(crate) fn default_shell_cmd() -> Vec<String> {
    let sh = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/bin/bash".into());
    vec![sh, "-l".into()]
}

pub(crate) fn resolve_cwd(raw: Option<&str>) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let expanded = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("~") => home.clone(),
        Some(s) if s.starts_with("~/") => format!("{home}/{}", &s[2..]),
        Some(s) => s.to_string(),
    };
    if Path::new(&expanded).is_dir() {
        expanded
    } else if Path::new(&home).is_dir() {
        home
    } else {
        "/tmp".into()
    }
}

pub(crate) fn apply_shim_canonical_echo(vp: &mut ViewportSnapshot, shim_mode_bits: u8) {
    // kore_pty_shim.c bit 0x01 = ICANON|ECHO (canonical local echo active)
    if (shim_mode_bits & 0x01) != 0 {
        vp.mode_bits |= mode_bits::CANONICAL_ECHO;
    } else {
        vp.mode_bits &= !mode_bits::CANONICAL_ECHO;
    }
}

pub(crate) fn bound_meta_command(cmd: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for arg in cmd {
        if bytes + arg.len() > 1500 {
            break;
        }
        bytes += arg.len() + 3;
        out.push(arg.clone());
    }
    out
}

/// Truncate a string to at most `max_bytes` along a UTF-8 char boundary so
/// serialized `ShimStoredMeta` JSON always fits well inside the shim's 4095-byte
/// `meta_json` buffer even after JSON escaping and block-ID re-keying.
pub(crate) fn bound_meta_str(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub(crate) fn bound_meta_cwd(cwd: &str) -> String {
    bound_meta_str(cwd, 1500)
}

pub(crate) fn bound_meta_name(name: &str) -> String {
    bound_meta_str(name, 256)
}
