//! Authoritative server-side VT engine for Kore v2 backed by `libghostty-vt`.
//!
//! Uses Ghostty's standalone zero-dependency C library (`libghostty-vt` 1.1.0+)
//! statically linked into Kore for SIMD-accelerated VT parsing, full Unicode /
//! grapheme cluster / CJK / Emoji width handling, resize reflow, Kitty keyboard
//! protocol, and compact viewport-first snapshots.

mod callbacks;
pub mod engine;
mod format;
pub mod sys;

use kore_proto::model::{CursorState, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;

pub use engine::{libghostty_version, GhosttyVtEngine};

/// Authoritative server-side VT engine contract.
pub trait VtEngine: Send {
    /// Feed raw PTY output bytes into the emulator.
    fn feed(&mut self, bytes: &[u8]);

    /// Resize the active grid (primary screen reflows wrapped lines via Ghostty).
    fn resize(&mut self, size: PaneSize);

    /// Current geometry.
    fn size(&self) -> PaneSize;

    /// Exact cursor coordinates & visibility.
    fn cursor(&self) -> CursorState;

    /// Active DEC/input mode bitmask (`kore_proto::model::mode_bits::*`).
    fn mode_bits(&self) -> u32;

    /// Current OSC 0/2 terminal title.
    fn title(&self) -> &str;

    /// Current OSC 7 / OSC 9 / OSC 1337 working directory (if reported by shell).
    fn cwd(&self) -> &str;

    /// Number of archived scrollback lines currently stored.
    fn scrollback_len(&self) -> usize;

    /// Serialize ONLY the visible viewport (~3-6 KiB) for <10ms first paint.
    /// Set `include_scrollback = true` only for durable disk checkpoints.
    fn viewport_snapshot(&self, seq: u64, include_scrollback: bool) -> ViewportSnapshot;

    /// Return a lazy slice of ANSI-formatted scrollback lines `[start..end)` (0 = oldest).
    fn scrollback_slice(&self, before_line: Option<usize>, count: usize) -> (usize, usize, Vec<String>);

    /// Render plain text tail (`lines` trailing lines from scrollback + viewport) for `kore capture`.
    fn plain_text_tail(&self, lines: usize, screen_only: bool) -> String;

    /// Render ANSI text tail (`lines` trailing lines) for `kore capture --ansi`.
    fn ansi_text_tail(&self, lines: usize, screen_only: bool) -> String;

    /// Drain any synthetic device query replies (DA1/DA2/DSR/DECRPM) generated while detached.
    fn take_pending_replies(&mut self) -> Vec<Vec<u8>>;

    /// Restore full grid, cursor, DEC mode bits, alt-screen, title, and cwd from a checkpoint snapshot.
    fn restore_snapshot(&mut self, snap: &ViewportSnapshot);

    /// Reset emulator grid and modes cleanly (e.g. on ring gap or dormant wake).
    fn reset(&mut self);
}

/// Construct the authoritative native VT engine backed by `libghostty-vt`.
pub fn create_engine(size: PaneSize, max_scrollback: usize) -> Box<dyn VtEngine> {
    Box::new(GhosttyVtEngine::new(size, max_scrollback))
}
