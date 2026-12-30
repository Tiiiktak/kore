//! Authoritative `VtEngine` backed by official `libghostty-vt` (SIMD VT parser,
//! full Unicode/grapheme/CJK/Emoji, resize reflow, Kitty keyboard, OSC 7/133/7501).

use std::ffi::{c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use kore_proto::model::{mode_bits, CursorState, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use kore_proto::terminal_event::{Osc133Parser, TerminalMetadataEvent};
use kore_proto::wire::ScrollbackChunk;

use crate::callbacks::{
    on_desktop_notification, on_program_status, on_progress_report, on_pwd_changed, on_reset,
    on_title_changed, on_write_pty, trim_trailing_empty_lines, CallbackState, MAX_CWD_CHARS,
    MAX_TITLE_CHARS,
};
use crate::format::{
    format_capture, format_range_lines, format_restore_ansi, format_selection_with_options,
    format_text_tail,
};
use crate::sys::*;
use crate::VtEngine;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecscusrScan {
    Ground,
    Esc,
    CsiParam,
    CsiSpace,
    CsiBang,
    Osc,
    OscEsc,
}

/// Tracks whether the running program has explicitly set a non-default DECSCUSR
/// cursor style (`CSI Ps SP q`, `Ps` in `1..=6`) vs. default (`0` / unset / RIS).
#[derive(Debug, Clone, Copy)]
struct DecscusrTracker {
    state: DecscusrScan,
    param: u16,
    has_digit: bool,
    explicit: bool,
}

impl Default for DecscusrTracker {
    fn default() -> Self {
        Self {
            state: DecscusrScan::Ground,
            param: 0,
            has_digit: false,
            explicit: false,
        }
    }
}

impl DecscusrTracker {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.state {
                DecscusrScan::Ground => {
                    if b == 0x1b {
                        self.state = DecscusrScan::Esc;
                    }
                }
                DecscusrScan::Esc => match b {
                    b'[' => {
                        self.param = 0;
                        self.has_digit = false;
                        self.state = DecscusrScan::CsiParam;
                    }
                    b']' => {
                        self.state = DecscusrScan::Osc;
                    }
                    b'c' => {
                        // RIS (Full Reset) clears explicit DECSCUSR back to user default.
                        self.explicit = false;
                        self.state = DecscusrScan::Ground;
                    }
                    0x1b => self.state = DecscusrScan::Esc,
                    _ => self.state = DecscusrScan::Ground,
                },
                DecscusrScan::CsiParam => {
                    if b.is_ascii_digit() {
                        self.param = self
                            .param
                            .saturating_mul(10)
                            .saturating_add(u16::from(b - b'0'));
                        self.has_digit = true;
                    } else if b == b' ' {
                        self.state = DecscusrScan::CsiSpace;
                    } else if b == b'!' && !self.has_digit {
                        self.state = DecscusrScan::CsiBang;
                    } else if b == 0x1b {
                        self.state = DecscusrScan::Esc;
                    } else {
                        self.state = DecscusrScan::Ground;
                    }
                }
                DecscusrScan::CsiBang => {
                    if b == b'p' {
                        // DECSTR (Soft Terminal Reset) clears explicit DECSCUSR back to user default.
                        self.explicit = false;
                        self.state = DecscusrScan::Ground;
                    } else if b == 0x1b {
                        self.state = DecscusrScan::Esc;
                    } else {
                        self.state = DecscusrScan::Ground;
                    }
                }
                DecscusrScan::CsiSpace => {
                    if b == b'q' {
                        let ps = if self.has_digit { self.param } else { 0 };
                        self.explicit = (1..=6).contains(&ps);
                        self.state = DecscusrScan::Ground;
                    } else if b == 0x1b {
                        self.state = DecscusrScan::Esc;
                    } else {
                        self.state = DecscusrScan::Ground;
                    }
                }
                DecscusrScan::Osc => {
                    if b == 0x07 {
                        self.state = DecscusrScan::Ground;
                    } else if b == 0x1b {
                        self.state = DecscusrScan::OscEsc;
                    }
                }
                DecscusrScan::OscEsc => {
                    if b == b'\\' {
                        self.state = DecscusrScan::Ground;
                    } else if b == b'[' {
                        self.param = 0;
                        self.has_digit = false;
                        self.state = DecscusrScan::CsiParam;
                    } else if b == b']' {
                        self.state = DecscusrScan::Osc;
                    } else {
                        self.state = DecscusrScan::Osc;
                    }
                }
            }
        }
    }
}

/// Safe, `Send` wrapper over a `libghostty-vt` `GhosttyTerminal` instance.
pub struct GhosttyVtEngine {
    raw: GhosttyTerminal,
    /// Heap-allocated callback state owned via raw pointer (`Box::into_raw`) so
    /// moving `GhosttyVtEngine` NEVER invalidates C's `GHOSTTY_TERMINAL_OPT_USERDATA`
    /// pointer under Stacked/Tree Borrows (`noalias`). Freed in `Drop` AFTER
    /// `ghostty_terminal_free(self.raw)`.
    cb: *mut CallbackState,
    size: PaneSize,
    max_scrollback: usize,
    decscusr: DecscusrTracker,
    /// Authoritative OSC 133 semantic prompt parser from `kore-proto` (shared
    /// with `kore-pty`'s command history tracker).
    osc133: Osc133Parser,
    /// Monotonic scrollback coordinate epoch (starts at 1; bumps on cols reflow,
    /// clear scrollback, RIS/reset, checkpoint restore, or full-buffer eviction).
    scrollback_epoch: u64,
    /// Monotonic 0-based index of the oldest retained scrollback row within
    /// `scrollback_epoch` (resets to 0 whenever `scrollback_epoch` increments).
    scrollback_base_line: u64,
    /// Single tracked Ghostty grid ref pinned to the newest primary scrollback row
    /// so exact eviction counts are measured in O(1) via `ghostty_tracked_grid_ref_point`.
    scrollback_anchor: Option<GhosttyTrackedGridRef>,
    /// Monotonic line index corresponding to `scrollback_anchor` within `scrollback_epoch`.
    scrollback_anchor_abs: u64,
}

// SAFETY: `GhosttyTerminal` and the heap `CallbackState` (`Box::into_raw`) are
// exclusively owned by `GhosttyVtEngine` with no shared interior mutability across threads.
unsafe impl Send for GhosttyVtEngine {}

/// Return the runtime version string reported by the linked `libghostty-vt`.
pub fn libghostty_version() -> &'static str {
    unsafe {
        let ptr = ghostty_version();
        if ptr.is_null() {
            "unknown"
        } else {
            CStr::from_ptr(ptr).to_str().unwrap_or("unknown")
        }
    }
}

/// Monotonic JS-safe (<= 52-bit) scrollback epoch namespace allocator.
/// High 36 bits encode 16ms monotonic wall-clock ticks since 2020-01-01 (forced
/// strictly increasing across instances within the same process via `LAST_NS`),
/// leaving the low 16 bits (65,535 bumps) for in-lifetime epoch increments.
/// Even after a SIGKILL crash following post-checkpoint epoch bumps, the next
/// daemon process / restored engine lands in a disjoint epoch namespace.
const EPOCH_2020_SECS: u64 = 1_577_836_800;
const EPOCH_COUNTER_BITS: u32 = 16;
const EPOCH_MAX_JS_SAFE: u64 = (1u64 << 52) - 1;

fn next_scrollback_epoch_base() -> u64 {
    static LAST_NS: AtomicU64 = AtomicU64::new(0);
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs().saturating_sub(EPOCH_2020_SECS);
    let ticks_16ms = secs
        .saturating_mul(64)
        .saturating_add(u64::from(dur.subsec_millis() / 16));
    let ns = loop {
        let prev = LAST_NS.load(Ordering::Relaxed);
        let cand = ticks_16ms.max(prev.saturating_add(1)).max(1);
        if LAST_NS
            .compare_exchange_weak(prev, cand, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            break cand;
        }
    };
    ((ns << EPOCH_COUNTER_BITS) | 1).min(EPOCH_MAX_JS_SAFE)
}

impl GhosttyVtEngine {
    pub fn new(size: PaneSize, max_scrollback: usize) -> Self {
        let sz = PaneSize::clamped(size.cols, size.rows, size.pixel_w, size.pixel_h);
        let mut raw: GhosttyTerminal = ptr::null_mut();
        let rc = unsafe { ghostty_terminal_new(ptr::null(), &mut raw, sz.cols, sz.rows) };
        assert_eq!(rc, GHOSTTY_SUCCESS, "ghostty_terminal_new failed: {rc}");

        let cb = Box::into_raw(Box::new(CallbackState::new()));
        let mut engine = Self {
            raw,
            cb,
            size: sz,
            max_scrollback,
            decscusr: DecscusrTracker::default(),
            osc133: Osc133Parser::new(),
            scrollback_epoch: next_scrollback_epoch_base(),
            scrollback_base_line: 0,
            scrollback_anchor: None,
            scrollback_anchor_abs: 0,
        };
        engine.install_callbacks_and_limits();
        engine.apply_pixel_size(sz);
        engine
    }

    #[inline]
    fn cb_ref(&self) -> &CallbackState {
        // SAFETY: `self.cb` is exclusively owned, valid for the lifetime of `self`,
        // and only accessed while C callbacks are not running.
        unsafe { &*self.cb }
    }

    #[inline]
    fn cb_mut(&mut self) -> &mut CallbackState {
        // SAFETY: `&mut self` guarantees exclusive access and no C callback is active.
        unsafe { &mut *self.cb }
    }

    fn install_callbacks_and_limits(&mut self) {
        let ud = self.cb as *const c_void;
        unsafe {
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_USERDATA, ud);
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                on_write_pty as GhosttyTerminalWritePtyFn as *const c_void,
            );
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_TITLE_CHANGED,
                on_title_changed as GhosttyTerminalTitleChangedFn as *const c_void,
            );
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_PWD_CHANGED,
                on_pwd_changed as GhosttyTerminalPwdChangedFn as *const c_void,
            );
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_DESKTOP_NOTIFICATION,
                on_desktop_notification as GhosttyTerminalDesktopNotificationFn as *const c_void,
            );
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_PROGRESS_REPORT,
                on_progress_report as GhosttyTerminalProgressReportFn as *const c_void,
            );
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_PROGRAM_STATUS,
                on_program_status as GhosttyTerminalProgramStatusFn as *const c_void,
            );
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_RESET,
                on_reset as GhosttyTerminalResetFn as *const c_void,
            );
        }
        self.apply_scrollback_limits();
    }

    fn apply_scrollback_limits(&mut self) {
        let max_lines = self.max_scrollback;
        let max_bytes = if max_lines == 0 {
            0usize
        } else {
            max_lines.saturating_mul(4096).max(4 * 1024 * 1024)
        };
        unsafe {
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                (&max_bytes as *const usize).cast(),
            );
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES,
                (&max_lines as *const usize).cast(),
            );
        }
    }

    fn apply_pixel_size(&mut self, sz: PaneSize) {
        let cell_w = u32::from(sz.pixel_w / sz.cols).max(1);
        let cell_h = u32::from(sz.pixel_h / sz.rows).max(1);
        unsafe {
            let _ = ghostty_terminal_resize(self.raw, sz.cols, sz.rows, cell_w, cell_h);
        }
    }

    fn is_alt_screen(&self) -> bool {
        let mut screen: GhosttyTerminalScreen = GHOSTTY_TERMINAL_SCREEN_PRIMARY;
        let rc = unsafe {
            ghostty_terminal_get(
                self.raw,
                GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN,
                (&mut screen as *mut GhosttyTerminalScreen).cast(),
            )
        };
        rc == GHOSTTY_SUCCESS && screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    fn get_mode(&self, mode: GhosttyMode) -> bool {
        let mut cfg = GhosttyTerminalModeConfig { mode, value: false };
        let rc = unsafe {
            ghostty_terminal_get(
                self.raw,
                GHOSTTY_TERMINAL_DATA_MODE,
                (&mut cfg as *mut GhosttyTerminalModeConfig).cast(),
            )
        };
        rc == GHOSTTY_SUCCESS && cfg.value
    }

    fn set_mode(&mut self, mode: GhosttyMode, value: bool) {
        let cfg = GhosttyTerminalModeConfig { mode, value };
        unsafe {
            let _ = ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_MODE,
                (&cfg as *const GhosttyTerminalModeConfig).cast(),
            );
        }
    }

    fn get_usize(&self, key: GhosttyTerminalData) -> usize {
        let mut val: usize = 0;
        let rc = unsafe { ghostty_terminal_get(self.raw, key, (&mut val as *mut usize).cast()) };
        if rc == GHOSTTY_SUCCESS {
            val
        } else {
            0
        }
    }

    fn get_u16(&self, key: GhosttyTerminalData) -> u16 {
        let mut val: u16 = 0;
        let rc = unsafe { ghostty_terminal_get(self.raw, key, (&mut val as *mut u16).cast()) };
        if rc == GHOSTTY_SUCCESS {
            val
        } else {
            0
        }
    }

    fn get_bool(&self, key: GhosttyTerminalData) -> bool {
        let mut val = false;
        let rc = unsafe { ghostty_terminal_get(self.raw, key, (&mut val as *mut bool).cast()) };
        rc == GHOSTTY_SUCCESS && val
    }

    fn clear_scrollback_anchor(&mut self) {
        if let Some(anchor) = self.scrollback_anchor.take() {
            unsafe { ghostty_tracked_grid_ref_free(anchor) };
        }
        self.scrollback_anchor_abs = 0;
    }

    fn bump_scrollback_epoch(&mut self) {
        self.clear_scrollback_anchor();
        self.scrollback_epoch = self.scrollback_epoch.saturating_add(1);
        self.scrollback_base_line = 0;
    }

    fn repin_scrollback_anchor(&mut self) {
        if self.is_alt_screen() {
            return;
        }
        let len = self.scrollback_len();
        if len == 0 {
            self.clear_scrollback_anchor();
            return;
        }
        let last_y = (len - 1) as u32;
        let pt = GhosttyPoint::new(GHOSTTY_POINT_TAG_SCREEN, 0, last_y);
        let rc = if let Some(anchor) = self.scrollback_anchor {
            unsafe { ghostty_tracked_grid_ref_set(anchor, self.raw, pt) }
        } else {
            let mut handle: GhosttyTrackedGridRef = ptr::null_mut();
            let r = unsafe { ghostty_terminal_grid_ref_track(self.raw, pt, &mut handle) };
            if r == GHOSTTY_SUCCESS && !handle.is_null() {
                self.scrollback_anchor = Some(handle);
            }
            r
        };
        if rc == GHOSTTY_SUCCESS {
            self.scrollback_anchor_abs = self.scrollback_base_line.saturating_add(u64::from(last_y));
        } else {
            self.clear_scrollback_anchor();
        }
    }

    fn update_scrollback_tracking(&mut self, before_len: usize, allow_active_pull: bool) {
        if self.cb_ref().reset_seen {
            self.cb_mut().reset_seen = false;
            self.bump_scrollback_epoch();
            self.repin_scrollback_anchor();
            return;
        }
        if self.is_alt_screen() {
            return;
        }
        let after_len = self.scrollback_len();
        if after_len == 0 {
            if allow_active_pull {
                if let Some(anchor) = self.scrollback_anchor {
                    let mut pt = GhosttyPointCoordinate { x: 0, y: 0 };
                    let ok = unsafe {
                        ghostty_tracked_grid_ref_has_value(anchor)
                            && ghostty_tracked_grid_ref_point(
                                anchor,
                                GHOSTTY_POINT_TAG_SCREEN,
                                &mut pt,
                            ) == GHOSTTY_SUCCESS
                    };
                    if ok && u64::from(pt.y) <= self.scrollback_anchor_abs {
                        let new_base = self.scrollback_anchor_abs - u64::from(pt.y);
                        if new_base >= self.scrollback_base_line {
                            // Rows-only grow pulled all scrollback rows into the active
                            // viewport; preserve anchor, base_line, and epoch so a later
                            // shrink returns those rows with identical coordinates.
                            self.scrollback_base_line = new_base;
                            return;
                        }
                    }
                }
            }
            if before_len > 0 || self.scrollback_anchor.is_some() || self.scrollback_base_line > 0 {
                self.bump_scrollback_epoch();
            } else {
                self.clear_scrollback_anchor();
            }
            return;
        }
        if let Some(anchor) = self.scrollback_anchor {
            let mut pt = GhosttyPointCoordinate { x: 0, y: 0 };
            let ok = unsafe {
                ghostty_tracked_grid_ref_has_value(anchor)
                    && ghostty_tracked_grid_ref_point(anchor, GHOSTTY_POINT_TAG_SCREEN, &mut pt)
                        == GHOSTTY_SUCCESS
            };
            // On a rows-only grow resize, Ghostty pulls the newest scrollback rows
            // into the active viewport so `pt.y >= after_len` while the anchor
            // remains valid and `pt.y <= scrollback_anchor_abs` — NOT an eviction.
            let in_range = (pt.y as usize) < after_len || allow_active_pull;
            if ok && in_range && u64::from(pt.y) <= self.scrollback_anchor_abs {
                let new_base = self.scrollback_anchor_abs - u64::from(pt.y);
                if new_base >= self.scrollback_base_line {
                    self.scrollback_base_line = new_base;
                } else {
                    // Coordinate shrank unexpectedly (e.g. clear/reflow); start fresh epoch.
                    self.bump_scrollback_epoch();
                }
            } else {
                // Anchor itself was evicted or cleared (CSI 3 J / >max_scrollback single burst).
                self.bump_scrollback_epoch();
            }
        }
        self.repin_scrollback_anchor();
    }

    /// Query `libghostty-vt` memory accounting (without decompressing scrollback pages).
    pub fn memory_usage(&self) -> Option<GhosttyTerminalMemoryUsage> {
        let mut usage = GhosttyTerminalMemoryUsage {
            size: std::mem::size_of::<GhosttyTerminalMemoryUsage>(),
            ..Default::default()
        };
        let rc = unsafe {
            ghostty_terminal_get(
                self.raw,
                GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,
                (&mut usage as *mut GhosttyTerminalMemoryUsage).cast(),
            )
        };
        if rc == GHOSTTY_SUCCESS { Some(usage) } else { None }
    }

    /// Run one bounded or full scrollback compression pass (`libghostty-vt` opportunistic page compression).
    pub fn compress_scrollback(&mut self, full: bool) -> GhosttyTerminalCompressionResult {
        let mode = if full {
            GHOSTTY_TERMINAL_COMPRESSION_MODE_FULL
        } else {
            GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL
        };
        let mut res: GhosttyTerminalCompressionResult = GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED;
        let rc = unsafe { ghostty_terminal_compress(self.raw, mode, &mut res) };
        if rc == GHOSTTY_SUCCESS {
            res
        } else {
            GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED
        }
    }

    /// Query the live cursor shape + blink state from `libghostty-vt` and map it
    /// to standard DECSCUSR parameter `1..=6` (1/2 block, 3/4 underline, 5/6 bar;
    /// odd = blinking, even = steady). Returns `0` (user default) when the
    /// program has not explicitly selected a non-default DECSCUSR style.
    fn cursor_decscusr_style(&self) -> u8 {
        if !self.decscusr.explicit {
            return 0;
        }
        let mut rs: GhosttyRenderState = ptr::null_mut();
        unsafe {
            if ghostty_render_state_new(ptr::null(), &mut rs) != GHOSTTY_SUCCESS || rs.is_null() {
                return 0;
            }
            struct Guard(GhosttyRenderState);
            impl Drop for Guard {
                fn drop(&mut self) {
                    unsafe { ghostty_render_state_free(self.0) };
                }
            }
            let _guard = Guard(rs);
            if ghostty_render_state_update(rs, self.raw) != GHOSTTY_SUCCESS {
                return 0;
            }
            let mut visual_style: GhosttyCursorStyle = GHOSTTY_CURSOR_STYLE_BLOCK;
            let mut blinking = false;
            if ghostty_render_state_get(
                rs,
                GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE,
                (&mut visual_style as *mut GhosttyCursorStyle).cast(),
            ) != GHOSTTY_SUCCESS
            {
                return 0;
            }
            let _ = ghostty_render_state_get(
                rs,
                GHOSTTY_RENDER_STATE_DATA_CURSOR_BLINKING,
                (&mut blinking as *mut bool).cast(),
            );
            match (visual_style, blinking) {
                (GHOSTTY_CURSOR_STYLE_BLOCK | GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW, true) => 1,
                (GHOSTTY_CURSOR_STYLE_BLOCK | GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW, false) => 2,
                (GHOSTTY_CURSOR_STYLE_UNDERLINE, true) => 3,
                (GHOSTTY_CURSOR_STYLE_UNDERLINE, false) => 4,
                (GHOSTTY_CURSOR_STYLE_BAR, true) => 5,
                (GHOSTTY_CURSOR_STYLE_BAR, false) => 6,
                _ => 0,
            }
        }
    }

    /// Borrow the underlying raw `GhosttyTerminal` handle (read-only FFI / diagnostics).
    pub fn raw_handle(&self) -> GhosttyTerminal {
        self.raw
    }
}

impl Drop for GhosttyVtEngine {
    fn drop(&mut self) {
        unsafe {
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_WRITE_PTY, ptr::null());
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, ptr::null());
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_PWD_CHANGED, ptr::null());
            ghostty_terminal_set(
                self.raw,
                GHOSTTY_TERMINAL_OPT_DESKTOP_NOTIFICATION,
                ptr::null(),
            );
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_PROGRESS_REPORT, ptr::null());
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_PROGRAM_STATUS, ptr::null());
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_RESET, ptr::null());
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_USERDATA, ptr::null());
            if let Some(anchor) = self.scrollback_anchor.take() {
                ghostty_tracked_grid_ref_free(anchor);
            }
            ghostty_terminal_free(self.raw);
            if !self.cb.is_null() {
                drop(Box::from_raw(self.cb));
                self.cb = ptr::null_mut();
            }
        }
    }
}

impl VtEngine for GhosttyVtEngine {
    fn feed(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.decscusr.feed(bytes);
            // OSC 133 semantic prompt events come from the single shared parser
            // in `kore-proto` (not libghostty's semantic prompt callback).
            for event in self.osc133.feed(bytes) {
                self.cb_mut().push_event(TerminalMetadataEvent::SemanticPrompt(event));
            }
            let before_len = if self.is_alt_screen() { 0 } else { self.scrollback_len() };
            unsafe {
                ghostty_terminal_vt_write(self.raw, bytes.as_ptr(), bytes.len());
            }
            self.update_scrollback_tracking(before_len, false);
        }
    }

    fn resize(&mut self, size: PaneSize) {
        let sz = PaneSize::clamped(size.cols, size.rows, size.pixel_w, size.pixel_h);
        let cols_changed = sz.cols != self.size.cols;
        let before_len = if self.is_alt_screen() { 0 } else { self.scrollback_len() };
        self.apply_pixel_size(sz);
        self.size = sz;
        if cols_changed {
            // Horizontal resize reflows wrapped scrollback rows, invalidating prior indices.
            self.bump_scrollback_epoch();
            self.repin_scrollback_anchor();
        } else {
            self.update_scrollback_tracking(before_len, true);
        }
    }

    fn size(&self) -> PaneSize {
        self.size
    }

    fn cursor(&self) -> CursorState {
        CursorState {
            x: self.get_u16(GHOSTTY_TERMINAL_DATA_CURSOR_X),
            y: self.get_u16(GHOSTTY_TERMINAL_DATA_CURSOR_Y),
            visible: self.get_bool(GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE),
            style: self.cursor_decscusr_style(),
        }
    }

    fn mode_bits(&self) -> u32 {
        let mut bits = 0u32;
        if self.is_alt_screen() {
            bits |= mode_bits::ALT_SCREEN;
        }
        if self.get_bool(GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE) {
            bits |= mode_bits::CURSOR_VISIBLE;
        }
        if self.get_bool(GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING) {
            bits |= mode_bits::MOUSE_ANY;
        }
        if self.get_mode(MODE_BRACKETED_PASTE) {
            bits |= mode_bits::BRACKETED_PASTE;
        }
        if self.get_mode(MODE_CURSOR_KEYS) {
            bits |= mode_bits::APP_CURSOR_KEYS;
        }
        if self.get_mode(MODE_FOCUS_EVENT) {
            bits |= mode_bits::FOCUS_EVENTS;
        }
        if self.get_mode(MODE_SYNCHRONIZED_OUTPUT) {
            bits |= mode_bits::SYNC_OUTPUT;
        }
        if self.get_mode(MODE_MOUSE_FORMAT_SGR) {
            bits |= mode_bits::MOUSE_SGR;
        }
        if self.get_mode(MODE_WRAPAROUND) {
            bits |= mode_bits::AUTO_WRAP;
        }
        let mut kitty_flags: u8 = 0;
        let krc = unsafe {
            ghostty_terminal_get(
                self.raw,
                GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
                (&mut kitty_flags as *mut u8).cast(),
            )
        };
        if krc == GHOSTTY_SUCCESS && kitty_flags != 0 {
            bits |= mode_bits::KITTY_KEYBOARD;
        }
        bits
    }

    fn title(&self) -> &str {
        &self.cb_ref().title
    }

    fn cwd(&self) -> &str {
        &self.cb_ref().cwd
    }

    fn scrollback_len(&self) -> usize {
        if self.is_alt_screen() {
            0
        } else {
            self.get_usize(GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS)
        }
    }

    fn viewport_snapshot(&self, seq: u64, include_scrollback: bool) -> ViewportSnapshot {
        let in_alt = self.is_alt_screen();
        let mut vp_lines = format_range_lines(
            self.raw,
            self.size.cols,
            GHOSTTY_POINT_TAG_ACTIVE,
            0,
            u32::from(self.size.rows.saturating_sub(1)),
            GHOSTTY_FORMATTER_FORMAT_VT,
            true,
        );
        trim_trailing_empty_lines(&mut vp_lines);
        let viewport_ansi = vp_lines.join("\r\n");

        let sb_len = if in_alt { 0 } else { self.scrollback_len() };
        let scrollback_ansi = if include_scrollback && !in_alt && sb_len > 0 {
            format_range_lines(
                self.raw,
                self.size.cols,
                GHOSTTY_POINT_TAG_SCREEN,
                0,
                sb_len.saturating_sub(1) as u32,
                GHOSTTY_FORMATTER_FORMAT_VT,
                false,
            )
            .join("\r\n")
        } else {
            String::new()
        };

        let restore_ansi = format_restore_ansi(self.raw);

        ViewportSnapshot {
            size: self.size,
            cursor: self.cursor(),
            mode_bits: self.mode_bits(),
            seq,
            scrollback_lines: sb_len,
            scrollback_base_line: self.scrollback_base_line,
            scrollback_epoch: self.scrollback_epoch,
            title: self.cb_ref().title.clone(),
            cwd: self.cb_ref().cwd.clone(),
            viewport_ansi,
            scrollback_ansi,
            restore_ansi,
        }
    }

    fn ghostty_snapshot_raw(&self) -> Option<Vec<u8>> {
        let mut out_ptr: *mut u8 = ptr::null_mut();
        let mut out_len: usize = 0;
        let rc = unsafe {
            ghostty_snapshot_encode_alloc(self.raw, ptr::null(), &mut out_ptr, &mut out_len)
        };
        if rc != GHOSTTY_SUCCESS || out_ptr.is_null() || out_len == 0 {
            if !out_ptr.is_null() {
                unsafe { ghostty_free(ptr::null(), out_ptr, out_len) };
            }
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(out_ptr, out_len).to_vec() };
        unsafe { ghostty_free(ptr::null(), out_ptr, out_len) };
        Some(bytes)
    }

    fn scrollback_slice(
        &self,
        before_line: Option<usize>,
        count: usize,
        req_epoch: Option<u64>,
    ) -> ScrollbackChunk {
        let base_u64 = self.scrollback_base_line;
        let epoch = self.scrollback_epoch;
        let base = usize::try_from(base_u64).unwrap_or(usize::MAX);
        let legacy = req_epoch.is_none();
        if self.is_alt_screen() {
            return ScrollbackChunk {
                start_line: if legacy { 0 } else { base },
                total_lines: 0,
                base_line: if legacy { 0 } else { base_u64 },
                epoch: if legacy { 0 } else { epoch },
                lines: Vec::new(),
            };
        }
        let total = self.scrollback_len();
        if req_epoch.is_some_and(|e| e != epoch) {
            return ScrollbackChunk {
                start_line: base,
                total_lines: total,
                base_line: base_u64,
                epoch,
                lines: Vec::new(),
            };
        }
        let abs_end_max = base.saturating_add(total);
        // Modern clients (`req_epoch: Some(e)`) speak monotonic absolute indices in
        // `[base, base + total]`. Legacy clients (`req_epoch: None`) speak relative
        // indices in `0..=total` for BOTH `before_line` and returned `start_line`,
        // so walking backward via `before_line = prev.start_line` paginates cleanly
        // down to `0` even after `base_line > 0`.
        let abs_end = match (req_epoch, before_line) {
            (Some(_), Some(b)) => b.clamp(base, abs_end_max),
            (None, Some(rel)) => base.saturating_add(rel.min(total)),
            (_, None) => abs_end_max,
        };
        let abs_start = abs_end.saturating_sub(count.clamp(1, 2000)).max(base);
        let rel_start = abs_start - base;
        if abs_start >= abs_end {
            return ScrollbackChunk {
                start_line: if legacy { rel_start } else { abs_start },
                total_lines: total,
                base_line: if legacy { 0 } else { base_u64 },
                epoch: if legacy { 0 } else { epoch },
                lines: Vec::new(),
            };
        }
        let rel_end = abs_end - base;
        let want = rel_end - rel_start;
        let mut lines = format_range_lines(
            self.raw,
            self.size.cols,
            GHOSTTY_POINT_TAG_SCREEN,
            rel_start as u32,
            (rel_end - 1) as u32,
            GHOSTTY_FORMATTER_FORMAT_VT,
            false,
        );
        if lines.len() > want {
            lines.truncate(want);
        }
        while lines.len() < want {
            lines.push(String::new());
        }
        ScrollbackChunk {
            start_line: if legacy { rel_start } else { abs_start },
            total_lines: total,
            base_line: if legacy { 0 } else { base_u64 },
            epoch: if legacy { 0 } else { epoch },
            lines,
        }
    }

    fn plain_text_tail(&self, lines: usize, screen_only: bool) -> String {
        format_text_tail(
            self.raw,
            self.size.cols,
            self.size.rows,
            self.get_usize(GHOSTTY_TERMINAL_DATA_TOTAL_ROWS),
            self.get_usize(GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS),
            self.is_alt_screen(),
            lines,
            screen_only,
            false,
        )
    }

    fn ansi_text_tail(&self, lines: usize, screen_only: bool) -> String {
        format_text_tail(
            self.raw,
            self.size.cols,
            self.size.rows,
            self.get_usize(GHOSTTY_TERMINAL_DATA_TOTAL_ROWS),
            self.get_usize(GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS),
            self.is_alt_screen(),
            lines,
            screen_only,
            true,
        )
    }

    fn capture(&self, opts: crate::CaptureOptions) -> String {
        format_capture(
            self.raw,
            self.size.cols,
            self.size.rows,
            self.get_usize(GHOSTTY_TERMINAL_DATA_TOTAL_ROWS),
            self.get_usize(GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS),
            self.is_alt_screen(),
            opts,
        )
    }

    fn format_content(&self, format: &str, trim: bool, unwrap: bool, extras: u32) -> String {
        let (emit, eff_extras) = match format {
            "vt" => (GHOSTTY_FORMATTER_FORMAT_VT, extras),
            "html" => (GHOSTTY_FORMATTER_FORMAT_HTML, GHOSTTY_FORMATTER_EXTRAS_NONE),
            _ => (GHOSTTY_FORMATTER_FORMAT_PLAIN, GHOSTTY_FORMATTER_EXTRAS_NONE),
        };
        format_selection_with_options(self.raw, None, emit, trim, unwrap, eff_extras)
    }

    fn take_pending_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.cb_mut().replies)
    }

    fn take_pending_events(&mut self) -> Vec<TerminalMetadataEvent> {
        self.cb_mut().events.drain(..).collect()
    }

    fn restore_snapshot(&mut self, snap: &ViewportSnapshot) {
        self.reset();
        if snap.size.cols > 0 && snap.size.rows > 0 {
            self.resize(snap.size);
        }
        if !snap.scrollback_ansi.is_empty() {
            self.feed(snap.scrollback_ansi.as_bytes());
            // Drop the history's last SGR before the line feeds: with a
            // background set, each scrolled-in row would be painted with it
            // (background color erase).
            self.feed(b"\x1b[0m");
            // One CRLF per screen row pushes every history line above the
            // screen; the ED 2 below would otherwise drop the ones still on it.
            self.feed(&b"\r\n".repeat(usize::from(self.size.rows)));
        }
        if (snap.mode_bits & mode_bits::ALT_SCREEN) != 0 {
            self.feed(b"\x1b[?1049h");
        }
        // Erase with a default pen even when the viewport is empty (e.g.
        // right after `clear`), so nothing from the history replay remains.
        if !snap.scrollback_ansi.is_empty() || !snap.viewport_ansi.is_empty() {
            self.feed(b"\x1b[0m\x1b[H\x1b[2J");
            self.feed(snap.viewport_ansi.as_bytes());
        }
        if !snap.restore_ansi.is_empty() {
            self.feed(snap.restore_ansi.as_bytes());
            self.set_mode(MODE_CURSOR_VISIBLE, snap.cursor.visible);
        } else {
            let cx = snap.cursor.x.min(self.size.cols.saturating_sub(1));
            let cy = snap.cursor.y.min(self.size.rows.saturating_sub(1));
            self.feed(format!("\x1b[{};{}H", cy + 1, cx + 1).as_bytes());

            self.set_mode(MODE_CURSOR_VISIBLE, snap.cursor.visible);
            self.set_mode(
                MODE_BRACKETED_PASTE,
                (snap.mode_bits & mode_bits::BRACKETED_PASTE) != 0,
            );
            self.set_mode(
                MODE_CURSOR_KEYS,
                (snap.mode_bits & mode_bits::APP_CURSOR_KEYS) != 0,
            );
            self.set_mode(
                MODE_FOCUS_EVENT,
                (snap.mode_bits & mode_bits::FOCUS_EVENTS) != 0,
            );
            self.set_mode(
                MODE_SYNCHRONIZED_OUTPUT,
                (snap.mode_bits & mode_bits::SYNC_OUTPUT) != 0,
            );
            self.set_mode(
                MODE_MOUSE_FORMAT_SGR,
                (snap.mode_bits & mode_bits::MOUSE_SGR) != 0,
            );
            self.set_mode(
                MODE_WRAPAROUND,
                (snap.mode_bits & mode_bits::AUTO_WRAP) != 0,
            );
            if (snap.mode_bits & mode_bits::MOUSE_ANY) != 0 {
                self.set_mode(MODE_MOUSE_EVENT_NORMAL, true);
            }
            // KITTY_KEYBOARD only says the flags were non-zero. Push the
            // disambiguate flag (1), the base level every kitty-aware program
            // requests; it lands on the active screen's stack. Same as the Apple
            // client's KoreVTEngine.apply.
            if (snap.mode_bits & mode_bits::KITTY_KEYBOARD) != 0 {
                self.feed(b"\x1b[>1u");
            }
        }
        if (1..=6).contains(&snap.cursor.style) {
            self.feed(format!("\x1b[{} q", snap.cursor.style).as_bytes());
        } else {
            self.decscusr.explicit = false;
        }

        if !snap.title.is_empty() {
            let s = GhosttyString {
                ptr: snap.title.as_ptr(),
                len: snap.title.len(),
            };
            unsafe {
                let _ = ghostty_terminal_set(
                    self.raw,
                    GHOSTTY_TERMINAL_OPT_TITLE,
                    (&s as *const GhosttyString).cast(),
                );
            }
            self.cb_mut().title = snap.title.chars().take(MAX_TITLE_CHARS).collect();
        }
        if !snap.cwd.is_empty() {
            let s = GhosttyString {
                ptr: snap.cwd.as_ptr(),
                len: snap.cwd.len(),
            };
            unsafe {
                let _ = ghostty_terminal_set(
                    self.raw,
                    GHOSTTY_TERMINAL_OPT_PWD,
                    (&s as *const GhosttyString).cast(),
                );
            }
            self.cb_mut().cwd = snap.cwd.chars().take(MAX_CWD_CHARS).collect();
        }
        {
            let cb = self.cb_mut();
            cb.replies.clear();
            cb.events.clear();
            cb.reset_seen = false;
        }
        // Allocate a fresh unique epoch namespace so even restoring a stale
        // checkpoint after a SIGKILL crash never collides with live epochs that
        // clients saw before the crash.
        let fresh = next_scrollback_epoch_base();
        self.scrollback_epoch = fresh
            .max(self.scrollback_epoch.saturating_add(1))
            .max(snap.scrollback_epoch.saturating_add(1));
        self.scrollback_base_line = 0;
        self.clear_scrollback_anchor();
        self.repin_scrollback_anchor();
    }

    fn reset(&mut self) {
        self.clear_scrollback_anchor();
        unsafe {
            ghostty_terminal_reset(self.raw);
        }
        self.apply_scrollback_limits();
        self.decscusr.reset();
        self.osc133.reset();
        {
            let cb = self.cb_mut();
            cb.title.clear();
            cb.cwd.clear();
            cb.replies.clear();
            cb.events.clear();
            cb.reset_seen = false;
        }
        self.bump_scrollback_epoch();
    }

    fn compress_scrollback(&mut self, full: bool) -> u64 {
        let res = GhosttyVtEngine::compress_scrollback(self, full);
        if res == GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED {
            0
        } else {
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kore_proto::terminal_event::{
        ProgressState, SemanticPromptKind, SemanticPromptPromptKind, TerminalMetadataEvent,
    };

    fn engine() -> GhosttyVtEngine {
        GhosttyVtEngine::new(PaneSize::default(), 100)
    }

    fn feed_str(engine: &mut GhosttyVtEngine, value: &str) -> Vec<TerminalMetadataEvent> {
        engine.feed(value.as_bytes());
        engine.take_pending_events()
    }

    #[test]
    fn program_status_events_parse_working_blocked_done_and_clear() {
        let mut engine = engine();
        let events = feed_str(
            &mut engine,
            "\x1b]7501;state=working:progress=42:app=cargo:title=QnVpbGQ=:msg=V29ya2luZw==\x1b\\",
        );
        assert_eq!(events.len(), 1);
        match &events[0] {
            TerminalMetadataEvent::ProgramStatus(event) => {
                assert_eq!(event.record.state, "working");
                assert_eq!(event.record.kind, "none");
                assert_eq!(event.record.progress, 42);
                assert_eq!(event.record.app, "cargo");
                assert_eq!(event.record.title, "Build");
                assert_eq!(event.record.message, "Working");
                assert!(event.record.updated_at > 0);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let events = feed_str(
            &mut engine,
            "\x1b]7501;state=blocked:kind=permission:msg=QXBwbHk/\x1b\\",
        );
        match &events[0] {
            TerminalMetadataEvent::ProgramStatus(event) => {
                assert_eq!(event.record.state, "blocked");
                assert_eq!(event.record.kind, "permission");
                assert_eq!(event.record.progress, -1);
                assert_eq!(event.record.message, "Apply?");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let events = feed_str(&mut engine, "\x1b]7501;state=done:msg=RG9uZQ==\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::ProgramStatus(event)
                if event.record.state == "done" && event.record.message == "Done"
        ));

        let events = feed_str(&mut engine, "\x1b]7501;state=clear\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::ProgramStatus(event)
                if event.record.state == "clear" && event.record.id.is_empty()
        ));
    }

    #[test]
    fn semantic_prompt_events_parse_all_phases() {
        let mut engine = engine();
        let events = feed_str(&mut engine, "\x1b]133;A\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::SemanticPrompt(event)
                if event.kind == SemanticPromptKind::PromptStart
                    && event.prompt_kind == SemanticPromptPromptKind::Primary
        ));

        let events = feed_str(&mut engine, "\x1b]133;B\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::SemanticPrompt(event)
                if event.kind == SemanticPromptKind::InputStart
        ));

        let events = feed_str(&mut engine, "\x1b]133;C\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::SemanticPrompt(event)
                if event.kind == SemanticPromptKind::OutputStart
        ));

        let events = feed_str(&mut engine, "\x1b]133;D;7\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::SemanticPrompt(event)
                if event.kind == SemanticPromptKind::CommandEnd
                    && event.has_exit_code
                    && event.exit_code == 7
        ));
    }

    #[test]
    fn desktop_notification_events_parse_osc9_and_osc777() {
        let mut engine = engine();
        let events = feed_str(&mut engine, "\x1b]9;Build finished\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::Notification(event)
                if event.source == "osc9" && event.title.is_empty() && event.body == "Build finished"
        ));

        let events = feed_str(&mut engine, "\x1b]777;notify;Build;All tests passed\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::Notification(event)
                if event.source == "osc777"
                    && event.title == "Build"
                    && event.body == "All tests passed"
        ));
    }

    #[test]
    fn progress_report_events_parse_all_states() {
        let mut engine = engine();
        let events = feed_str(&mut engine, "\x1b]9;4;1;64\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::Progress(event)
                if event.state == ProgressState::Set && event.progress == 64
        ));

        let events = feed_str(&mut engine, "\x1b]9;4;3;0\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::Progress(event)
                if event.state == ProgressState::Indeterminate
        ));

        let events = feed_str(&mut engine, "\x1b]9;4;0;0\x1b\\");
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::Progress(event) if event.state == ProgressState::Remove
        ));
    }

    #[test]
    fn restore_snapshot_keeps_every_history_line_across_the_viewport_erase() {
        // Six history lines on a four-row screen: after feeding them, the
        // last four still sit on the screen. restore_snapshot must push all
        // of them into scrollback before its ED 2 clears the screen.
        let snap = ViewportSnapshot {
            size: PaneSize {
                cols: 20,
                rows: 4,
                pixel_w: 0,
                pixel_h: 0,
            },
            cursor: CursorState {
                x: 3,
                y: 1,
                visible: true,
                style: 0,
            },
            mode_bits: mode_bits::CURSOR_VISIBLE | mode_bits::AUTO_WRAP,
            seq: 42,
            scrollback_lines: 6,
            scrollback_base_line: 0,
            scrollback_epoch: 1,
            title: String::new(),
            cwd: String::new(),
            viewport_ansi: "top\r\nnow".to_string(),
            scrollback_ansi: (0..6)
                .map(|i| format!("old {i}"))
                .collect::<Vec<_>>()
                .join("\r\n"),
            restore_ansi: String::new(),
        };
        let mut engine = GhosttyVtEngine::new(PaneSize::default(), 100);
        engine.restore_snapshot(&snap);

        assert_eq!(engine.scrollback_len(), 6);
        let chunk = engine.scrollback_slice(None, 6, None);
        assert_eq!((chunk.start_line, chunk.total_lines), (0, 6));
        let plain: Vec<String> = chunk
            .lines
            .iter()
            .map(|line| strip_ansi(line).trim_end().to_string())
            .collect();
        assert_eq!(
            plain,
            (0..6).map(|i| format!("old {i}")).collect::<Vec<_>>()
        );

        let screen = engine.plain_text_tail(4, true);
        let rows: Vec<&str> = screen.lines().map(str::trim_end).collect();
        assert_eq!(rows.first().copied(), Some("top"));
        assert_eq!(rows.get(1).copied(), Some("now"));
        assert_eq!(engine.cursor().y, 1);
        assert_eq!(engine.cursor().x, 3);
    }

    #[test]
    fn restore_snapshot_does_not_leak_scrollback_sgr_into_an_empty_viewport() {
        // The last history line leaves a blue background pen set and the
        // viewport is empty (the user just ran `clear`). Neither the line
        // feeds that push history off the screen nor later output may pick
        // up that background.
        let snap = ViewportSnapshot {
            size: PaneSize {
                cols: 10,
                rows: 3,
                pixel_w: 0,
                pixel_h: 0,
            },
            cursor: CursorState {
                x: 0,
                y: 0,
                visible: true,
                style: 0,
            },
            mode_bits: mode_bits::CURSOR_VISIBLE | mode_bits::AUTO_WRAP,
            seq: 1,
            scrollback_lines: 2,
            scrollback_base_line: 0,
            scrollback_epoch: 1,
            title: String::new(),
            cwd: String::new(),
            viewport_ansi: String::new(),
            scrollback_ansi: "plain\r\n\x1b[44mblue".to_string(),
            restore_ansi: String::new(),
        };
        let mut engine = GhosttyVtEngine::new(PaneSize::default(), 100);
        engine.restore_snapshot(&snap);
        assert_eq!(engine.scrollback_len(), 2);

        // A blank cell with a background would show up as an SGR in the
        // formatted screen; a clean screen formats to nothing.
        let screen = engine.ansi_text_tail(3, true);
        assert!(
            !screen.contains("\x1b["),
            "screen rows picked up the history pen: {screen:?}"
        );

        engine.feed(b"x");
        let screen = engine.ansi_text_tail(3, true);
        assert_eq!(strip_ansi(&screen).trim_end(), "x");
        assert!(
            !screen.contains("\x1b["),
            "output after the seed picked up the history pen: {screen:?}"
        );
    }

    #[test]
    fn restore_snapshot_restores_kitty_keyboard() {
        let snapshot = |bits: u32| ViewportSnapshot {
            size: PaneSize {
                cols: 20,
                rows: 4,
                pixel_w: 0,
                pixel_h: 0,
            },
            cursor: CursorState {
                x: 0,
                y: 0,
                visible: true,
                style: 0,
            },
            mode_bits: bits,
            seq: 1,
            scrollback_lines: 0,
            scrollback_base_line: 0,
            scrollback_epoch: 1,
            title: String::new(),
            cwd: String::new(),
            viewport_ansi: "x".to_string(),
            scrollback_ansi: String::new(),
            restore_ansi: String::new(),
        };
        // The flags live on each screen's own stack; the bit must survive
        // a restore on either screen.
        for screen in [0, mode_bits::ALT_SCREEN] {
            let bits = screen | mode_bits::CURSOR_VISIBLE | mode_bits::KITTY_KEYBOARD;
            let mut engine = engine();
            engine.restore_snapshot(&snapshot(bits));
            assert_eq!(engine.mode_bits(), bits, "screen bit {screen}");
        }

        // A restore without the bit drops flags pushed before it.
        let mut engine = engine();
        engine.feed(b"\x1b[>1u");
        engine.restore_snapshot(&snapshot(mode_bits::CURSOR_VISIBLE));
        assert_eq!(engine.mode_bits() & mode_bits::KITTY_KEYBOARD, 0);
    }

    #[test]
    fn cursor_style_reports_real_decscusr_and_roundtrips() {
        for expected in 1u8..=6 {
            let mut src = GhosttyVtEngine::new(PaneSize::clamped(20, 5, 160, 80), 100);
            src.feed(format!("\x1b[{expected} qhello").as_bytes());
            assert_eq!(
                src.cursor().style,
                expected,
                "DECSCUSR {expected} should report real style"
            );

            let snap = src.viewport_snapshot(10, false);
            assert_eq!(snap.cursor.style, expected);

            let mut dst = GhosttyVtEngine::new(PaneSize::clamped(20, 5, 160, 80), 100);
            dst.restore_snapshot(&snap);
            assert_eq!(
                dst.cursor().style,
                expected,
                "DECSCUSR {expected} should survive snapshot restore"
            );
        }
    }

    #[test]
    fn restore_ansi_preserves_scroll_region_kitty_flags_and_modes() {
        let mut src = GhosttyVtEngine::new(PaneSize::clamped(24, 6, 192, 96), 100);
        // Set DECSTBM scroll region (rows 2..5), mouse any-event (1003) + SGR (1006),
        // grapheme cluster mode (2027), Kitty keyboard flags 15, and red SGR pen.
        src.feed(b"header\r\n\x1b[2;5r\x1b[?1003h\x1b[?1006h\x1b[?2027h\x1b[>15u\x1b[3;2H\x1b[31m");
        let snap = src.viewport_snapshot(77, false);
        assert!(
            !snap.restore_ansi.is_empty(),
            "restore_ansi must capture non-default VT state"
        );
        assert!(
            snap.restore_ansi.contains("\x1b[2;5r"),
            "DECSTBM missing from restore_ansi: {:?}",
            snap.restore_ansi
        );
        assert!(
            snap.restore_ansi.contains("\x1b[?1003h"),
            "mouse 1003 missing from restore_ansi: {:?}",
            snap.restore_ansi
        );
        assert!(
            snap.restore_ansi.contains("\x1b[=15;1u"),
            "exact kitty flags missing from restore_ansi: {:?}",
            snap.restore_ansi
        );

        let mut dst = GhosttyVtEngine::new(PaneSize::clamped(24, 6, 192, 96), 100);
        dst.restore_snapshot(&snap);
        assert_eq!(dst.cursor().x, src.cursor().x);
        assert_eq!(dst.cursor().y, src.cursor().y);
        assert_eq!(dst.mode_bits(), src.mode_bits());
        // Verify exact kitty keyboard flags (15, not just 1) survived restore!
        let mut kitty_flags: u8 = 0;
        let rc = unsafe {
            ghostty_terminal_get(
                dst.raw_handle(),
                GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS,
                (&mut kitty_flags as *mut u8).cast(),
            )
        };
        assert_eq!(rc, GHOSTTY_SUCCESS);
        assert_eq!(kitty_flags, 15, "exact kitty flags must survive restore_ansi");

        // Verify DECSTBM scroll region is active: writing 6 newlines at row 5 scrolls
        // inside rows 2..5 without disturbing row 1 ("header").
        dst.feed(b"\x1b[5;1HlineA\r\nlineB\r\nlineC\r\nlineD\r\nlineE");
        let screen = dst.plain_text_tail(6, true);
        assert!(
            screen.starts_with("header"),
            "row 1 header should stay pinned above DECSTBM scroll region: {screen:?}"
        );
    }

    fn strip_ansi(value: &str) -> String {
        let mut out = String::new();
        let mut chars = value.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                if chars.peek() == Some(&'[') {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                } else {
                    chars.next();
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn reset_clears_pending_terminal_events() {
        let mut engine = engine();
        engine.feed(b"\x1b]9;4;1;10\x1b\\");
        engine.reset();
        assert!(engine.take_pending_events().is_empty());
    }

    #[test]
    fn cursor_style_reports_zero_when_default_and_resets_on_zero_or_ris() {
        let mut engine = engine();
        engine.feed(b"hello world");
        assert_eq!(engine.cursor().style, 0, "fresh terminal must report default cursor style 0");

        engine.feed(b"\x1b[5 q");
        assert_eq!(engine.cursor().style, 5);

        // DECSCUSR 0 resets back to user default (0), NOT steady block (2).
        engine.feed(b"\x1b[0 q");
        assert_eq!(engine.cursor().style, 0);

        // Chunked DECSCUSR across feeds
        engine.feed(b"\x1b[");
        engine.feed(b"6 ");
        engine.feed(b"q");
        assert_eq!(engine.cursor().style, 6);

        // RIS resets back to 0
        engine.feed(b"\x1bc");
        assert_eq!(engine.cursor().style, 0);

        // DECSTR (CSI ! p soft reset) also resets back to 0
        engine.feed(b"\x1b[4 q");
        assert_eq!(engine.cursor().style, 4);
        engine.feed(b"\x1b[!p");
        assert_eq!(engine.cursor().style, 0, "DECSTR must reset cursor style back to 0");

        // Restoring a snapshot with style=0 must keep style=0
        let snap = engine.viewport_snapshot(1, false);
        assert_eq!(snap.cursor.style, 0);
        let mut dst = GhosttyVtEngine::new(PaneSize::clamped(80, 24, 640, 384), 200);
        dst.restore_snapshot(&snap);
        assert_eq!(dst.cursor().style, 0);
    }

    #[test]
    fn scrollback_base_line_tracks_eviction_and_epoch_bumps_on_reflow_and_clear() {
        // Use a multi-page scrollback cap (800 lines, >2 Ghostty pages at 120 cols)
        // so page-granularity pruning keeps newer scrollback pages intact — just like
        // production's 10,000-line cap.
        let mut engine = GhosttyVtEngine::new(PaneSize::clamped(120, 4, 960, 64), 800);
        for i in 0..20 {
            engine.feed(format!("L{i:04}\r\n").as_bytes());
        }
        let vp1 = engine.viewport_snapshot(10, false);
        let e0 = vp1.scrollback_epoch;
        assert!(e0 >= 1 && e0 <= EPOCH_MAX_JS_SAFE);
        assert_eq!(vp1.scrollback_base_line, 0);
        assert!(vp1.scrollback_lines >= 15);
        // Record the exact line content at monotonic index 10 before eviction.
        let before = engine.scrollback_slice(Some(11), 1, Some(e0));
        assert_eq!(before.epoch, e0);
        assert_eq!(before.base_line, 0);
        assert_eq!(before.start_line, 10);
        let line_at_10 = strip_ansi(&before.lines[0]).trim_end().to_string();
        assert_eq!(line_at_10, "L0010");

        // Feed enough wide lines in small chunks to span multiple Ghostty pages and
        // force real page-granularity scrollback pruning while keeping our tracked anchor alive.
        for i in 20..3000 {
            engine.feed(format!("L{i:04}\r\n").as_bytes());
        }
        let vp2 = engine.viewport_snapshot(20, false);
        assert_eq!(
            vp2.scrollback_epoch, e0,
            "incremental eviction should stay in epoch {e0} and advance base_line"
        );
        assert!(
            vp2.scrollback_base_line > 0,
            "expected base_line > 0 after multi-page ring eviction (sb_lines={}), got {}",
            vp2.scrollback_lines,
            vp2.scrollback_base_line
        );
        let tail = engine.scrollback_slice(None, 5, Some(e0));
        assert_eq!(tail.epoch, e0);
        assert_eq!(tail.base_line, vp2.scrollback_base_line);
        assert_eq!(tail.lines.len(), 5);
        // Verify monotonic coordinate matches the exact printed line number!
        for (idx, raw) in tail.lines.iter().enumerate() {
            let abs_line = tail.start_line + idx;
            let text = strip_ansi(raw).trim_end().to_string();
            assert_eq!(
                text,
                format!("L{abs_line:04}"),
                "monotonic scrollback index {abs_line} drifted after eviction"
            );
        }

        // Horizontal resize (cols change) MUST bump scrollback_epoch and reset base_line to 0.
        engine.resize(PaneSize::clamped(60, 4, 480, 64));
        let vp3 = engine.viewport_snapshot(30, false);
        assert_eq!(vp3.scrollback_epoch, e0 + 1);
        assert_eq!(vp3.scrollback_base_line, 0);

        // Requesting with stale epoch e0 returns empty lines and advertises e0 + 1.
        let stale = engine.scrollback_slice(None, 5, Some(e0));
        assert_eq!(stale.epoch, e0 + 1);
        assert!(stale.lines.is_empty());

        // CSI 3 J (clear scrollback) MUST bump scrollback_epoch.
        engine.feed(b"\x1b[3J");
        let vp4 = engine.viewport_snapshot(40, false);
        assert_eq!(vp4.scrollback_epoch, e0 + 2);
        assert_eq!(vp4.scrollback_base_line, 0);
        assert_eq!(vp4.scrollback_lines, 0);
    }

    #[test]
    fn ghostty_snapshot_raw_roundtrips_through_decoder() {
        let mut src = GhosttyVtEngine::new(PaneSize::clamped(80, 24, 640, 384), 200);
        src.feed(b"\x1b[31mGHOST_HELLO\x1b[0m\r\n");
        let raw = src
            .ghostty_snapshot_raw()
            .expect("ghostty_snapshot_encode_alloc should succeed");
        assert!(!raw.is_empty());

        let mut dec: GhosttySnapshotDecoder = ptr::null_mut();
        let rc = unsafe {
            ghostty_snapshot_decoder_new_buf(ptr::null(), &mut dec, raw.as_ptr(), raw.len())
        };
        assert_eq!(rc, GHOSTTY_SUCCESS);
        let mut decoded_term: GhosttyTerminal = ptr::null_mut();
        let rc = unsafe { ghostty_snapshot_decoder_ready(dec, &mut decoded_term) };
        assert_eq!(rc, GHOSTTY_SUCCESS);
        let _ = unsafe { ghostty_snapshot_decoder_next(dec) };
        unsafe { ghostty_snapshot_decoder_free(dec) };
        assert!(!decoded_term.is_null());
        unsafe { ghostty_terminal_free(decoded_term) };
    }

    #[test]
    fn semantic_prompt_parser_captures_command_and_edge_cases() {
        let mut engine = engine();

        // Prompt kinds from `k=p|r|s|c`, command captured from typed input.
        let events = feed_str(
            &mut engine,
            "\x1b]133;A;k=r\x07$ \x1b]133;B\x07echo \x1b[32mhi\x1b[0m\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;3\x07",
        );
        assert_eq!(events.len(), 4);
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::SemanticPrompt(e)
                if e.kind == SemanticPromptKind::PromptStart
                    && e.prompt_kind == SemanticPromptPromptKind::Right
        ));
        assert!(matches!(
            &events[2],
            TerminalMetadataEvent::SemanticPrompt(e)
                if e.kind == SemanticPromptKind::OutputStart && e.command == "echo hi"
        ));
        assert!(matches!(
            &events[3],
            TerminalMetadataEvent::SemanticPrompt(e)
                if e.kind == SemanticPromptKind::CommandEnd
                    && e.has_exit_code
                    && e.exit_code == 3
        ));

        // Explicit `cmdline=` wins and `D` without a code reports none.
        let events = feed_str(
            &mut engine,
            "\x1b]133;C;cmdline=make%20test\x07\x1b]133;D\x07",
        );
        assert!(matches!(
            &events[0],
            TerminalMetadataEvent::SemanticPrompt(e)
                if e.kind == SemanticPromptKind::OutputStart && e.command == "make%20test"
        ));
        assert!(matches!(
            &events[1],
            TerminalMetadataEvent::SemanticPrompt(e)
                if e.kind == SemanticPromptKind::CommandEnd && !e.has_exit_code
        ));

        // Alt-screen does not suppress OSC 133 parsing; unknown OSC is ignored.
        let events = feed_str(
            &mut engine,
            "\x1b[?1049h\x1b]7;file://host/tmp\x07\x1b]133;A\x07\x1b]133;D;0\x07\x1b[?1049l",
        );
        assert_eq!(events.len(), 2);
        assert_eq!(engine.cwd(), "/tmp");
    }
}
