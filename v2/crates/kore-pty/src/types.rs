//! Shared types, constants, and pure helpers for `PtyManager`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use kore_proto::model::{mode_bits, BlockInfo, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::terminal_event::{
    ProcessOwner, ProgramStatusState, ProgressEvent, RexProgramStatusRecord, SemanticPromptEvent,
    TerminalMetadataEvent,
};
use kore_vt::VtEngine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::osc7577::{Osc7577Scanner, ProgramResumeSummary};

pub(crate) const DEFAULT_RING_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const DEFAULT_SCROLLBACK_LINES: usize = 10_000;
pub(crate) const RESIZE_LEASE_TTL: Duration = Duration::from_secs(30);
pub(crate) const SHIM_INPUT_CHUNK: usize = 64 * 1024;
/// Bounded per-block shim input queue capacity so slow PTY backpressure reaches
/// callers and WebSocket `term_input_ack` without unbounded memory growth.
pub(crate) const SHIM_INPUT_QUEUE_CAP: usize = 16;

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
    SeqGap {
        seq: u64,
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
    TitleChanged {
        block_id: String,
        title: String,
        owner: Option<ProcessOwner>,
    },
    PwdChanged {
        block_id: String,
        pwd: String,
        owner: Option<ProcessOwner>,
    },
    Bell {
        block_id: String,
    },
    ProgressReport {
        block_id: String,
        progress: ProgressEvent,
    },
    SemanticPrompt {
        block_id: String,
        event: SemanticPromptEvent,
    },
    ChildExited {
        block_id: String,
        exit_code: i32,
        error: Option<String>,
    },
    ClipboardWritten {
        block_id: String,
        id: u64,
        selection: String,
        data: String,
        total: u64,
    },
}

/// Result of attaching to a block: immediate viewport-first snapshot + optional delta + live stream.
pub struct BlockAttach {
    pub block: BlockInfo,
    /// Present when client cannot delta-resume (`since_seq == 0` or evicted).
    pub viewport: Option<ViewportSnapshot>,
    /// Optional raw libghostty-vt snapshot bytes captured atomically under the
    /// exact same per-block state lock as `viewport` so `GHOSTSNP` metadata `seq`
    /// and raw VT bytes can never diverge.
    pub ghostty_raw: Option<Vec<u8>>,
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
    /// Optional v2.1 `window:<uuid>` placed window ID injected as `KORE_WINDOW`.
    pub window_id: Option<String>,
    /// Optional explicit coding-agent profile (`claude`, `codex`, `agy`, `generic`).
    pub agent_profile: Option<String>,
    pub cwd: Option<String>,
    pub command: Option<Vec<String>>,
    pub size: Option<PaneSize>,
    pub env: Vec<(String, String)>,
    pub ephemeral: bool,
}

pub(crate) struct ShimInput {
    pub(crate) data: Bytes,
    pub(crate) done: Option<oneshot::Sender<()>>,
}

pub(crate) enum ShimCtrl {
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
    pub(crate) node_label: String,
    pub(crate) node_ip: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum BellScanState {
    #[default]
    Ground,
    Esc,
    StringSeq,
    StringSeqEsc,
}

/// Minimal VT-aware scanner that detects standalone `BEL` (`0x07`) while ignoring
/// `BEL` terminators inside OSC/DCS/APC/PM/SOS control strings.
#[derive(Debug, Clone, Default)]
pub(crate) struct BellScanner {
    state: BellScanState,
}

impl BellScanner {
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> bool {
        let mut saw_bell = false;
        for &b in bytes {
            match self.state {
                BellScanState::Ground => {
                    if b == 0x07 {
                        saw_bell = true;
                    } else if b == 0x1b {
                        self.state = BellScanState::Esc;
                    }
                }
                BellScanState::Esc => {
                    if matches!(b, b']' | b'P' | b'_' | b'^' | b'X') {
                        self.state = BellScanState::StringSeq;
                    } else if b == 0x1b {
                        self.state = BellScanState::Esc;
                    } else {
                        self.state = BellScanState::Ground;
                    }
                }
                BellScanState::StringSeq => {
                    if b == 0x07 {
                        // OSC terminator, NOT a standalone bell.
                        self.state = BellScanState::Ground;
                    } else if b == 0x1b {
                        self.state = BellScanState::StringSeqEsc;
                    }
                }
                BellScanState::StringSeqEsc => {
                    if b == b'\\' {
                        self.state = BellScanState::Ground;
                    } else if matches!(b, b']' | b'P' | b'_' | b'^' | b'X') {
                        self.state = BellScanState::StringSeq;
                    } else {
                        self.state = BellScanState::Ground;
                    }
                }
            }
        }
        saw_bell
    }
}

/// Bounded per-block OSC 52 clipboard copy entry.
#[derive(Debug, Clone)]
pub struct ClipboardEntry {
    pub id: u64,
    pub selection: String,
    pub data: String,
    pub created_at: Instant,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Osc52Scanner {
    in_esc: bool,
    in_osc: bool,
    osc_esc: bool,
    buf: Vec<u8>,
}

const MAX_OSC52_RAW_BYTES: usize = 512 * 1024;

impl Osc52Scanner {
    /// Scan PTY output bytes for `ESC ] 52 ; <selection> ; <base64> (BEL | ST)` sequences.
    /// Returns a list of `(selection, decoded_utf8)` copies emitted in this chunk.
    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Vec<(String, String)> {
        use base64::engine::general_purpose::STANDARD as B64;

        let mut out = Vec::new();
        for &b in bytes {
            if self.in_osc {
                if self.osc_esc {
                    self.osc_esc = false;
                    if b == b'\\' {
                        self.in_osc = false;
                        if let Some(parsed) = Self::parse_osc52(&self.buf, &B64) {
                            out.push(parsed);
                        }
                        self.buf.clear();
                        continue;
                    }
                    // Spurious ESC inside OSC resets scanner.
                    self.in_osc = false;
                    self.buf.clear();
                    if b == b']' {
                        self.in_osc = true;
                    }
                    continue;
                }
                if b == 0x07 {
                    self.in_osc = false;
                    if let Some(parsed) = Self::parse_osc52(&self.buf, &B64) {
                        out.push(parsed);
                    }
                    self.buf.clear();
                } else if b == 0x1b {
                    self.osc_esc = true;
                } else if self.buf.len() < MAX_OSC52_RAW_BYTES {
                    self.buf.push(b);
                }
                continue;
            }
            if self.in_esc {
                self.in_esc = false;
                if b == b']' {
                    self.in_osc = true;
                    self.buf.clear();
                } else if b == 0x1b {
                    self.in_esc = true;
                }
                continue;
            }
            if b == 0x1b {
                self.in_esc = true;
            }
        }
        out
    }

    fn parse_osc52(raw: &[u8], b64: &impl base64::Engine) -> Option<(String, String)> {
        let s = std::str::from_utf8(raw).ok()?;
        let rest = s.strip_prefix("52;")?;
        let (sel, payload) = rest.split_once(';')?;
        let trimmed = payload.trim();
        // Query `?` is not a write.
        if trimmed == "?" {
            return None;
        }
        let cleaned: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let decoded = b64.decode(cleaned.as_bytes()).ok()?;
        let text = String::from_utf8_lossy(&decoded).into_owned();
        Some((sel.to_string(), text))
    }
}

/// Bounded ring of recent OSC 52 clipboard copies for one terminal block.
#[derive(Debug, Default)]
pub(crate) struct ClipboardRing {
    next_id: u64,
    entries: std::collections::VecDeque<ClipboardEntry>,
}

impl ClipboardRing {
    const MAX_ENTRIES: usize = 16;
    const TTL: Duration = Duration::from_secs(120);

    pub(crate) fn push(&mut self, selection: String, data: String) -> ClipboardEntry {
        let now = Instant::now();
        self.entries.retain(|e| now.duration_since(e.created_at) <= Self::TTL);
        while self.entries.len() >= Self::MAX_ENTRIES {
            self.entries.pop_front();
        }
        self.next_id = self.next_id.saturating_add(1).max(1);
        let entry = ClipboardEntry {
            id: self.next_id,
            selection,
            data,
            created_at: now,
        };
        self.entries.push_back(entry.clone());
        entry
    }

    pub(crate) fn get(&mut self, id: Option<u64>) -> Option<ClipboardEntry> {
        let now = Instant::now();
        self.entries.retain(|e| now.duration_since(e.created_at) <= Self::TTL);
        match id {
            None | Some(0) => self.entries.back().cloned(),
            Some(want) => self.entries.iter().find(|e| e.id == want).cloned(),
        }
    }
}

/// One completed command recorded via OSC 133 semantic prompt markers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandHistoryEntry {
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
}

/// Snapshot of a block's OSC 133 command tracking state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandHistorySnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<CommandHistoryEntry>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Osc133ScanState {
    #[default]
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

/// Streaming OSC 133 (`A` prompt start, `B` input start, `C` output/exec start,
/// `D[;exit]` command finished) command history tracker for one terminal block.
#[derive(Debug, Default)]
pub(crate) struct Osc133CommandTracker {
    scan: Osc133ScanState,
    osc_buf: Vec<u8>,
    capturing_input: bool,
    input_buf: Vec<u8>,
    last_command: Option<String>,
    last_exit_code: Option<i32>,
    last_prompt_at: Option<u64>,
    running_command: Option<String>,
    running_started_at: Option<u64>,
    history: std::collections::VecDeque<CommandHistoryEntry>,
}

impl Osc133CommandTracker {
    const MAX_HISTORY: usize = 64;
    const MAX_INPUT_BYTES: usize = 4096;
    const MAX_OSC_BYTES: usize = 4096;

    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.scan {
                Osc133ScanState::Ground => {
                    if b == 0x1b {
                        self.scan = Osc133ScanState::Esc;
                    } else if self.capturing_input {
                        self.push_input_byte(b);
                    }
                }
                Osc133ScanState::Esc => {
                    if b == b']' {
                        self.osc_buf.clear();
                        self.scan = Osc133ScanState::Osc;
                    } else if b == b'[' {
                        self.scan = Osc133ScanState::Csi;
                    } else if b == 0x1b {
                        self.scan = Osc133ScanState::Esc;
                    } else {
                        self.scan = Osc133ScanState::Ground;
                    }
                }
                Osc133ScanState::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        self.scan = Osc133ScanState::Ground;
                    }
                }
                Osc133ScanState::Osc => {
                    if b == 0x07 {
                        let raw = std::mem::take(&mut self.osc_buf);
                        self.handle_osc(&raw);
                        self.scan = Osc133ScanState::Ground;
                    } else if b == 0x1b {
                        self.scan = Osc133ScanState::OscEsc;
                    } else if self.osc_buf.len() < Self::MAX_OSC_BYTES {
                        self.osc_buf.push(b);
                    }
                }
                Osc133ScanState::OscEsc => {
                    if b == b'\\' {
                        let raw = std::mem::take(&mut self.osc_buf);
                        self.handle_osc(&raw);
                        self.scan = Osc133ScanState::Ground;
                    } else if b == b']' {
                        self.osc_buf.clear();
                        self.scan = Osc133ScanState::Osc;
                    } else {
                        self.osc_buf.clear();
                        self.scan = Osc133ScanState::Ground;
                    }
                }
            }
        }
    }

    fn push_input_byte(&mut self, b: u8) {
        match b {
            0x08 | 0x7f => {
                // Backspace / DEL: pop last UTF-8 character.
                while let Some(last) = self.input_buf.pop() {
                    if (last & 0xc0) != 0x80 {
                        break;
                    }
                }
            }
            b'\r' | b'\n' => {
                if self.input_buf.last().copied() != Some(b' ') && !self.input_buf.is_empty() {
                    self.input_buf.push(b' ');
                }
            }
            0x00..=0x07 | 0x0b..=0x0c | 0x0e..=0x1f => {}
            _ => {
                if self.input_buf.len() < Self::MAX_INPUT_BYTES {
                    self.input_buf.push(b);
                }
            }
        }
    }

    fn handle_osc(&mut self, raw: &[u8]) {
        let Ok(s) = std::str::from_utf8(raw) else {
            return;
        };
        let Some(rest) = s.strip_prefix("133;") else {
            return;
        };
        let mut parts = rest.split(';');
        let Some(kind) = parts.next() else {
            return;
        };
        let now = unix_now();
        match kind {
            "A" => {
                self.capturing_input = false;
                self.input_buf.clear();
                self.last_prompt_at = Some(now);
                // If a previous command never emitted `133;D`, finalize it cleanly.
                if let Some(cmd) = self.running_command.take() {
                    let started_at = self.running_started_at.take();
                    self.last_command = Some(cmd.clone());
                    self.push_history(CommandHistoryEntry {
                        command: cmd,
                        exit_code: None,
                        started_at,
                        finished_at: Some(now),
                    });
                }
            }
            "B" => {
                self.capturing_input = true;
                self.input_buf.clear();
                if self.last_prompt_at.is_none() {
                    self.last_prompt_at = Some(now);
                }
            }
            "C" => {
                self.capturing_input = false;
                let explicit_cmd = parts.find_map(|p| {
                    p.strip_prefix("cmdline=")
                        .or_else(|| p.strip_prefix("cmdline_url="))
                        .map(|v| v.trim().to_string())
                        .filter(|v| !v.is_empty())
                });
                let captured = String::from_utf8_lossy(&self.input_buf)
                    .trim()
                    .to_string();
                self.input_buf.clear();
                let cmd = explicit_cmd.or_else(|| (!captured.is_empty()).then_some(captured));
                self.running_command = cmd;
                self.running_started_at = Some(now);
            }
            "D" => {
                self.capturing_input = false;
                self.input_buf.clear();
                let exit_code = parts.next().and_then(|s| s.trim().parse::<i32>().ok());
                if exit_code.is_some() {
                    self.last_exit_code = exit_code;
                }
                let started_at = self.running_started_at.take();
                if let Some(cmd) = self.running_command.take() {
                    self.last_command = Some(cmd.clone());
                    self.push_history(CommandHistoryEntry {
                        command: cmd,
                        exit_code,
                        started_at,
                        finished_at: Some(now),
                    });
                }
            }
            _ => {}
        }
    }

    fn push_history(&mut self, entry: CommandHistoryEntry) {
        while self.history.len() >= Self::MAX_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(entry);
    }

    pub(crate) fn snapshot(&self) -> CommandHistorySnapshot {
        CommandHistorySnapshot {
            last_command: self.last_command.clone(),
            last_exit_code: self.last_exit_code,
            last_prompt_at: self.last_prompt_at,
            running_command: self.running_command.clone(),
            history: self.history.iter().cloned().collect(),
        }
    }
}

pub(crate) struct ManagedBlock {
    pub(crate) info: BlockInfo,
    pub(crate) command: Vec<String>,
    pub(crate) sock_path: PathBuf,
    pub(crate) vt: Box<dyn VtEngine>,
    pub(crate) ring: crate::ring::ByteRing,
    pub(crate) tx: broadcast::Sender<BlockEvent>,
    pub(crate) input_tx: Option<mpsc::Sender<ShimInput>>,
    pub(crate) ctrl_tx: Option<mpsc::UnboundedSender<ShimCtrl>>,
    /// True while `writer_task` is actively writing `C2S_INPUT` to the shim UDS.
    pub(crate) input_writing: Arc<AtomicBool>,
    pub(crate) lease: Option<ResizeLease>,
    pub(crate) fg_pgid: u32,
    pub(crate) shim_mode_bits: u8,
    pub(crate) waking: bool,
    pub(crate) last_output_at: Option<Instant>,
    pub(crate) last_fg_owner_at: Option<Instant>,
    pub(crate) cached_fg_owner: Option<kore_proto::terminal_event::ProcessOwner>,
    pub(crate) resume_token: String,
    pub(crate) home_node_id: Option<String>,
    pub(crate) window_id: Option<String>,
    pub(crate) agent_profile: Option<String>,
    pub(crate) program_status: ProgramStatusState,
    pub(crate) osc7577: Osc7577Scanner,
    pub(crate) bell_scanner: BellScanner,
    pub(crate) osc52: Osc52Scanner,
    pub(crate) clipboard: ClipboardRing,
    pub(crate) command_history: Osc133CommandTracker,
}

/// One block's isolated mutable state.
///
/// `PtyManager::blocks` is a registry of `Arc<BlockSlot>` and its mutex is only
/// ever held for lookup / insert / remove / list of those `Arc`s. Every
/// per-block operation clones the `Arc` out, drops the registry guard, and then
/// locks this slot, so VT feed/capture/checkpoint work (and any blocking I/O)
/// on one block never serializes pumps or client operations for other blocks.
pub(crate) struct BlockSlot {
    state: Mutex<ManagedBlock>,
}

impl BlockSlot {
    pub(crate) fn new(blk: ManagedBlock) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(blk),
        })
    }

    /// Lock this block's state. Poison is ignored so one panicking handler can
    /// never wedge every other block's operations.
    pub(crate) fn lock(&self) -> MutexGuard<'_, ManagedBlock> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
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
    // kore_pty_shim.c MODE_CANONICAL_ECHO = 0x20 (bit 5 = ICANON|ECHO)
    if (shim_mode_bits & 0x20) != 0 {
        vp.mode_bits |= mode_bits::CANONICAL_ECHO;
    } else {
        vp.mode_bits &= !mode_bits::CANONICAL_ECHO;
    }
}

/// Bound a JSON-serialized string value so `serde_json::to_string(prefix).len()`
/// (including quotes and JSON escapes like `\"` or `\u001b`) never exceeds
/// `max_json_bytes`, cutting strictly on a UTF-8 char boundary (L5).
pub(crate) fn bound_meta_str(s: &str, max_json_bytes: usize) -> String {
    if serde_json::to_string(s)
        .map(|j| j.len() <= max_json_bytes)
        .unwrap_or(false)
    {
        return s.to_string();
    }
    // Binary search on char-boundary byte offsets in `0..=s.len()`.
    let mut lo = 0usize;
    let mut hi = s.len().min(max_json_bytes);
    while hi > 0 && !s.is_char_boundary(hi) {
        hi -= 1;
    }
    while lo < hi {
        let mid_raw = lo + (hi - lo + 1) / 2;
        let mut mid = mid_raw;
        while mid > lo && !s.is_char_boundary(mid) {
            mid -= 1;
        }
        if mid == lo {
            // Try stepping forward to the next char boundary <= hi.
            let mut next = mid_raw;
            while next <= hi && !s.is_char_boundary(next) {
                next += 1;
            }
            if next > hi {
                break;
            }
            mid = next;
        }
        let fits = serde_json::to_string(&s[..mid])
            .map(|j| j.len() <= max_json_bytes)
            .unwrap_or(false);
        if fits {
            lo = mid;
        } else {
            hi = mid.saturating_sub(1);
            while hi > lo && !s.is_char_boundary(hi) {
                hi -= 1;
            }
        }
    }
    s[..lo].to_string()
}

pub(crate) fn bound_meta_command(cmd: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut json_bytes = 2usize; // `[]`
    for arg in cmd {
        let encoded_len = serde_json::to_string(arg)
            .map(|j| j.len())
            .unwrap_or(usize::MAX);
        let sep = usize::from(!out.is_empty());
        if json_bytes.saturating_add(sep).saturating_add(encoded_len) > 1500 {
            break;
        }
        json_bytes += sep + encoded_len;
        out.push(arg.clone());
    }
    out
}

pub(crate) fn bound_meta_cwd(cwd: &str) -> String {
    bound_meta_str(cwd, 1500)
}

pub(crate) fn bound_meta_name(name: &str) -> String {
    bound_meta_str(name, 256)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_meta_respects_json_escaped_size_on_quotes_and_controls() {
        let quotes = "\"".repeat(1500);
        let bounded_q = bound_meta_cwd(&quotes);
        let json_q = serde_json::to_string(&bounded_q).unwrap();
        assert!(json_q.len() <= 1500, "escaped quotes exceeded 1500: {}", json_q.len());

        let ctrls = "\x1b".repeat(800);
        let bounded_c = bound_meta_cwd(&ctrls);
        let json_c = serde_json::to_string(&bounded_c).unwrap();
        assert!(json_c.len() <= 1500, "escaped controls exceeded 1500: {}", json_c.len());

        let cmd: Vec<String> = (0..10).map(|_| "\"".repeat(300)).collect();
        let bounded_cmd = bound_meta_command(&cmd);
        let json_cmd = serde_json::to_string(&bounded_cmd).unwrap();
        assert!(json_cmd.len() <= 1500, "escaped command exceeded 1500: {}", json_cmd.len());
    }

    #[test]
    fn osc133_tracker_records_running_and_completed_commands() {
        let mut tracker = Osc133CommandTracker::default();
        tracker.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07echo \x1b[32mhello\x1b[0m\r\n\x1b]133;C\x07");
        let mid = tracker.snapshot();
        assert_eq!(mid.running_command.as_deref(), Some("echo hello"));
        assert!(mid.last_prompt_at.is_some());
        assert!(mid.history.is_empty());

        tracker.feed(b"hello\r\n\x1b]133;D;0\x07");
        let after1 = tracker.snapshot();
        assert_eq!(after1.running_command, None);
        assert_eq!(after1.last_command.as_deref(), Some("echo hello"));
        assert_eq!(after1.last_exit_code, Some(0));
        assert_eq!(after1.history.len(), 1);
        assert_eq!(after1.history[0].command, "echo hello");
        assert_eq!(after1.history[0].exit_code, Some(0));

        // Second command with ST terminator and non-zero exit code + backspace editing
        tracker.feed(b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\falsx\x7fe\x1b]133;C\x1b\\\x1b]133;D;1\x1b\\");
        let after2 = tracker.snapshot();
        assert_eq!(after2.last_command.as_deref(), Some("false"));
        assert_eq!(after2.last_exit_code, Some(1));
        assert_eq!(after2.history.len(), 2);
        assert_eq!(after2.history[1].command, "false");
        assert_eq!(after2.history[1].exit_code, Some(1));
    }
}
