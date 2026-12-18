//! Authoritative `VtEngine` backed by official `libghostty-vt` (SIMD VT parser,
//! full Unicode/grapheme/CJK/Emoji, resize reflow, Kitty keyboard, OSC 7/133/7501).

use std::ffi::{c_void, CStr};
use std::ptr;

use kore_proto::model::{mode_bits, CursorState, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;

use crate::callbacks::{
    on_pwd_changed, on_reset, on_title_changed, on_write_pty, trim_trailing_empty_lines,
    CallbackState, MAX_CWD_CHARS, MAX_TITLE_CHARS,
};
use crate::format::{format_range_lines, format_text_tail};
use crate::sys::*;
use crate::VtEngine;

/// Safe, `Send` wrapper over a `libghostty-vt` `GhosttyTerminal` instance.
pub struct GhosttyVtEngine {
    raw: GhosttyTerminal,
    cb: Box<CallbackState>,
    size: PaneSize,
    max_scrollback: usize,
}

// SAFETY: `GhosttyTerminal` and `Box<CallbackState>` are exclusively owned by
// `GhosttyVtEngine` with no shared interior mutability across threads.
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

impl GhosttyVtEngine {
    pub fn new(size: PaneSize, max_scrollback: usize) -> Self {
        let sz = PaneSize::clamped(size.cols, size.rows, size.pixel_w, size.pixel_h);
        let mut raw: GhosttyTerminal = ptr::null_mut();
        let rc = unsafe { ghostty_terminal_new(ptr::null(), &mut raw, sz.cols, sz.rows) };
        assert_eq!(rc, GHOSTTY_SUCCESS, "ghostty_terminal_new failed: {rc}");

        let mut engine = Self {
            raw,
            cb: Box::new(CallbackState::new()),
            size: sz,
            max_scrollback,
        };
        engine.install_callbacks_and_limits();
        engine.apply_pixel_size(sz);
        engine
    }

    fn install_callbacks_and_limits(&mut self) {
        let ud = (&mut *self.cb) as *mut CallbackState as *const c_void;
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
        if rc == GHOSTTY_SUCCESS { val } else { 0 }
    }

    fn get_u16(&self, key: GhosttyTerminalData) -> u16 {
        let mut val: u16 = 0;
        let rc = unsafe { ghostty_terminal_get(self.raw, key, (&mut val as *mut u16).cast()) };
        if rc == GHOSTTY_SUCCESS { val } else { 0 }
    }

    fn get_bool(&self, key: GhosttyTerminalData) -> bool {
        let mut val = false;
        let rc = unsafe { ghostty_terminal_get(self.raw, key, (&mut val as *mut bool).cast()) };
        rc == GHOSTTY_SUCCESS && val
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
        unsafe {
            let _ = ghostty_terminal_compress(self.raw, mode, &mut res);
        }
        res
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
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_RESET, ptr::null());
            ghostty_terminal_set(self.raw, GHOSTTY_TERMINAL_OPT_USERDATA, ptr::null());
            ghostty_terminal_free(self.raw);
        }
    }
}

impl VtEngine for GhosttyVtEngine {
    fn feed(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            unsafe {
                ghostty_terminal_vt_write(self.raw, bytes.as_ptr(), bytes.len());
            }
        }
    }

    fn resize(&mut self, size: PaneSize) {
        let sz = PaneSize::clamped(size.cols, size.rows, size.pixel_w, size.pixel_h);
        self.apply_pixel_size(sz);
        self.size = sz;
    }

    fn size(&self) -> PaneSize {
        self.size
    }

    fn cursor(&self) -> CursorState {
        CursorState {
            x: self.get_u16(GHOSTTY_TERMINAL_DATA_CURSOR_X),
            y: self.get_u16(GHOSTTY_TERMINAL_DATA_CURSOR_Y),
            visible: self.get_bool(GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE),
            style: 0,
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
        &self.cb.title
    }

    fn cwd(&self) -> &str {
        &self.cb.cwd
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

        ViewportSnapshot {
            size: self.size,
            cursor: self.cursor(),
            mode_bits: self.mode_bits(),
            seq,
            scrollback_lines: sb_len,
            title: self.cb.title.clone(),
            cwd: self.cb.cwd.clone(),
            viewport_ansi,
            scrollback_ansi,
        }
    }

    fn scrollback_slice(&self, before_line: Option<usize>, count: usize) -> (usize, usize, Vec<String>) {
        if self.is_alt_screen() {
            return (0, 0, Vec::new());
        }
        let total = self.scrollback_len();
        let end = before_line.unwrap_or(total).min(total);
        let start = end.saturating_sub(count.clamp(1, 2000));
        if start >= end {
            return (start, total, Vec::new());
        }
        let want = end - start;
        let mut lines = format_range_lines(
            self.raw,
            self.size.cols,
            GHOSTTY_POINT_TAG_SCREEN,
            start as u32,
            (end - 1) as u32,
            GHOSTTY_FORMATTER_FORMAT_VT,
            false,
        );
        if lines.len() > want {
            lines.truncate(want);
        }
        while lines.len() < want {
            lines.push(String::new());
        }
        (start, total, lines)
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

    fn take_pending_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.cb.replies)
    }

    fn restore_snapshot(&mut self, snap: &ViewportSnapshot) {
        self.reset();
        if snap.size.cols > 0 && snap.size.rows > 0 {
            self.resize(snap.size);
        }
        if !snap.scrollback_ansi.is_empty() {
            self.feed(snap.scrollback_ansi.as_bytes());
            self.feed(b"\r\n");
        }
        if (snap.mode_bits & mode_bits::ALT_SCREEN) != 0 {
            self.feed(b"\x1b[?1049h");
        }
        if !snap.viewport_ansi.is_empty() {
            self.feed(b"\x1b[0m\x1b[H\x1b[2J");
            self.feed(snap.viewport_ansi.as_bytes());
        }
        let cx = snap.cursor.x.min(self.size.cols.saturating_sub(1));
        let cy = snap.cursor.y.min(self.size.rows.saturating_sub(1));
        self.feed(format!("\x1b[{};{}H", cy + 1, cx + 1).as_bytes());

        self.set_mode(MODE_CURSOR_VISIBLE, snap.cursor.visible);
        self.set_mode(MODE_BRACKETED_PASTE, (snap.mode_bits & mode_bits::BRACKETED_PASTE) != 0);
        self.set_mode(MODE_CURSOR_KEYS, (snap.mode_bits & mode_bits::APP_CURSOR_KEYS) != 0);
        self.set_mode(MODE_FOCUS_EVENT, (snap.mode_bits & mode_bits::FOCUS_EVENTS) != 0);
        self.set_mode(MODE_SYNCHRONIZED_OUTPUT, (snap.mode_bits & mode_bits::SYNC_OUTPUT) != 0);
        self.set_mode(MODE_MOUSE_FORMAT_SGR, (snap.mode_bits & mode_bits::MOUSE_SGR) != 0);
        self.set_mode(MODE_WRAPAROUND, (snap.mode_bits & mode_bits::AUTO_WRAP) != 0);
        if (snap.mode_bits & mode_bits::MOUSE_ANY) != 0 {
            self.set_mode(MODE_MOUSE_EVENT_NORMAL, true);
        }

        if !snap.title.is_empty() {
            let s = GhosttyString { ptr: snap.title.as_ptr(), len: snap.title.len() };
            unsafe {
                let _ = ghostty_terminal_set(
                    self.raw,
                    GHOSTTY_TERMINAL_OPT_TITLE,
                    (&s as *const GhosttyString).cast(),
                );
            }
            self.cb.title = snap.title.chars().take(MAX_TITLE_CHARS).collect();
        }
        if !snap.cwd.is_empty() {
            let s = GhosttyString { ptr: snap.cwd.as_ptr(), len: snap.cwd.len() };
            unsafe {
                let _ = ghostty_terminal_set(
                    self.raw,
                    GHOSTTY_TERMINAL_OPT_PWD,
                    (&s as *const GhosttyString).cast(),
                );
            }
            self.cb.cwd = snap.cwd.chars().take(MAX_CWD_CHARS).collect();
        }
        self.cb.replies.clear();
    }

    fn reset(&mut self) {
        unsafe {
            ghostty_terminal_reset(self.raw);
        }
        self.apply_scrollback_limits();
        self.cb.title.clear();
        self.cb.cwd.clear();
        self.cb.replies.clear();
    }
}
