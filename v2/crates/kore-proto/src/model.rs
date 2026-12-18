//! Single authoritative domain model for Kore v2 (REX-aligned: Host -> Session -> Window -> Block).

use serde::{Deserialize, Serialize};

/// Exact terminal geometry including pixel dimensions (CSI 14t / Sixel / Kitty graphics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSize {
    pub cols: u16,
    pub rows: u16,
    #[serde(default)]
    pub pixel_w: u16,
    #[serde(default)]
    pub pixel_h: u16,
}

impl Default for PaneSize {
    fn default() -> Self {
        Self {
            cols: 120,
            rows: 36,
            pixel_w: 960,
            pixel_h: 576,
        }
    }
}

impl PaneSize {
    pub fn clamped(cols: u16, rows: u16, pixel_w: u16, pixel_h: u16) -> Self {
        let c = cols.clamp(10, 500);
        let r = rows.clamp(3, 250);
        let pw = if pixel_w > 0 { pixel_w } else { c.saturating_mul(8) };
        let ph = if pixel_h > 0 { pixel_h } else { r.saturating_mul(16) };
        Self {
            cols: c,
            rows: r,
            pixel_w: pw,
            pixel_h: ph,
        }
    }
}

/// Authoritative cursor coordinates & visibility — ONE struct across VT, daemon, wire, and clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorState {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
    pub style: u8,
}

impl Default for CursorState {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            visible: true,
            style: 0,
        }
    }
}

/// Bitmask of active terminal DEC / input modes (matching `PROTOCOL_V2.md` §2.2).
pub mod mode_bits {
    pub const ALT_SCREEN: u32 = 1 << 0;
    pub const CURSOR_VISIBLE: u32 = 1 << 1;
    pub const MOUSE_ANY: u32 = 1 << 2;
    pub const BRACKETED_PASTE: u32 = 1 << 3;
    pub const APP_CURSOR_KEYS: u32 = 1 << 4;
    pub const FOCUS_EVENTS: u32 = 1 << 5;
    pub const SYNC_OUTPUT: u32 = 1 << 6;
    pub const CANONICAL_ECHO: u32 = 1 << 7;
    pub const MOUSE_SGR: u32 = 1 << 8;
    pub const AUTO_WRAP: u32 = 1 << 9;
    pub const KITTY_KEYBOARD: u32 = 1 << 10;
}

/// Lifecycle state of a PTY block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockStatus {
    Running,
    Dormant,
    Exited,
}

/// Detected AI coding agent state inside a terminal block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentActivity {
    #[default]
    Idle,
    Working,
    WaitingInput,
    Blocked,
    Error,
    Done,
}

/// Authoritative metadata for a coding agent detected inside a block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AgentBinding {
    pub provider: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub transcript_path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub first_prompt: String,
    #[serde(default)]
    pub activity: AgentActivity,
    #[serde(default)]
    pub fg_process: String,
    #[serde(default)]
    pub fg_pid: Option<u32>,
    #[serde(default)]
    pub binding_confidence: String,
}

/// A terminal pane (`Block` in REX terminology).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockInfo {
    pub id: String,
    pub name: String,
    pub session_id: String,
    pub host_id: String,
    pub cwd: String,
    pub title: String,
    #[serde(default)]
    pub custom_title: String,
    #[serde(default)]
    pub title_source: String,
    pub status: BlockStatus,
    pub size: PaneSize,
    pub seq: u64,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub fg_process: String,
    #[serde(default)]
    pub fg_pid: Option<u32>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub ephemeral: bool,
    #[serde(default)]
    pub agent: Option<AgentBinding>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// Layout tree node for multi-pane windows (authoritative on daemon).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayoutNode {
    Leaf { block_id: String },
    Split {
        axis: SplitAxis,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

/// A workspace tab (`Window`) holding one or more split `Block`s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: String,
    pub title: String,
    pub focused_block_id: String,
    #[serde(default)]
    pub zoomed_block_id: Option<String>,
    pub layout: LayoutNode,
}

/// A logical session grouping windows on a host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub name: String,
    pub host_id: String,
    pub active_window_id: String,
    pub windows: Vec<WindowInfo>,
}

/// Host node descriptor (local daemon or remote host connected via Relay).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    pub host_id: String,
    pub label: String,
    pub hostname: String,
    pub version: String,
    pub online: bool,
    pub blocks: usize,
    pub uptime_s: u64,
}
