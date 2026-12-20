//! Raw C-ABI FFI bindings to official `libghostty-vt` (1.1.0+).
//!
//! Verified directly against `<ghostty/vt/*.h>` for 1.1.0.

#![allow(dead_code, non_camel_case_types)]

use std::ffi::{c_char, c_int, c_void};

pub type GhosttyResult = c_int;

pub const GHOSTTY_SUCCESS: GhosttyResult = 0;
pub const GHOSTTY_OUT_OF_MEMORY: GhosttyResult = -1;
pub const GHOSTTY_INVALID_VALUE: GhosttyResult = -2;
pub const GHOSTTY_OUT_OF_SPACE: GhosttyResult = -3;
pub const GHOSTTY_NO_VALUE: GhosttyResult = -4;

#[repr(C)]
pub struct GhosttyTerminalImpl {
    _opaque: [u8; 0],
}

#[repr(C)]
pub struct GhosttyFormatterImpl {
    _opaque: [u8; 0],
}

#[repr(C)]
pub struct GhosttySnapshotDecoderImpl {
    _opaque: [u8; 0],
}

#[repr(C)]
pub struct GhosttyTrackedGridRefImpl {
    _opaque: [u8; 0],
}

pub type GhosttyTerminal = *mut GhosttyTerminalImpl;
pub type GhosttyFormatter = *mut GhosttyFormatterImpl;
pub type GhosttySnapshotDecoder = *mut GhosttySnapshotDecoderImpl;
pub type GhosttyTrackedGridRef = *mut GhosttyTrackedGridRefImpl;
pub type GhosttyAllocator = c_void;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyString {
    pub ptr: *const u8,
    pub len: usize,
}

impl Default for GhosttyString {
    fn default() -> Self {
        Self {
            ptr: std::ptr::null(),
            len: 0,
        }
    }
}

pub type GhosttyMode = u16;

pub const fn ghostty_mode_new(value: u16, ansi: bool) -> GhosttyMode {
    (value & 0x7FFF) | ((ansi as u16) << 15)
}

pub const MODE_CURSOR_KEYS: GhosttyMode = ghostty_mode_new(1, false);
pub const MODE_WRAPAROUND: GhosttyMode = ghostty_mode_new(7, false);
pub const MODE_CURSOR_VISIBLE: GhosttyMode = ghostty_mode_new(25, false);
pub const MODE_MOUSE_EVENT_NORMAL: GhosttyMode = ghostty_mode_new(1000, false);
pub const MODE_FOCUS_EVENT: GhosttyMode = ghostty_mode_new(1004, false);
pub const MODE_MOUSE_FORMAT_SGR: GhosttyMode = ghostty_mode_new(1006, false);
pub const MODE_BRACKETED_PASTE: GhosttyMode = ghostty_mode_new(2004, false);
pub const MODE_SYNCHRONIZED_OUTPUT: GhosttyMode = ghostty_mode_new(2026, false);

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyTerminalModeConfig {
    pub mode: GhosttyMode,
    pub value: bool,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyPointCoordinate {
    pub x: u16,
    pub y: u32,
}

pub type GhosttyPointTag = c_int;
pub const GHOSTTY_POINT_TAG_ACTIVE: GhosttyPointTag = 0;
pub const GHOSTTY_POINT_TAG_VIEWPORT: GhosttyPointTag = 1;
pub const GHOSTTY_POINT_TAG_SCREEN: GhosttyPointTag = 2;
pub const GHOSTTY_POINT_TAG_HISTORY: GhosttyPointTag = 3;

#[repr(C)]
#[derive(Clone, Copy)]
pub union GhosttyPointValue {
    pub coordinate: GhosttyPointCoordinate,
    pub _padding: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GhosttyPoint {
    pub tag: GhosttyPointTag,
    pub value: GhosttyPointValue,
}

impl GhosttyPoint {
    pub const fn new(tag: GhosttyPointTag, x: u16, y: u32) -> Self {
        Self {
            tag,
            value: GhosttyPointValue {
                coordinate: GhosttyPointCoordinate { x, y },
            },
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyGridRef {
    pub node: *mut c_void,
    pub x: u16,
    pub y: u16,
}

impl Default for GhosttyGridRef {
    fn default() -> Self {
        Self {
            node: std::ptr::null_mut(),
            x: 0,
            y: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GhosttySelection {
    pub start: GhosttyGridRef,
    pub end: GhosttyGridRef,
    pub rectangle: bool,
}

pub type GhosttyTerminalScreen = c_int;
pub const GHOSTTY_TERMINAL_SCREEN_PRIMARY: GhosttyTerminalScreen = 0;
pub const GHOSTTY_TERMINAL_SCREEN_ALTERNATE: GhosttyTerminalScreen = 1;

pub type GhosttyTerminalOption = c_int;
pub const GHOSTTY_TERMINAL_OPT_USERDATA: GhosttyTerminalOption = 1;
pub const GHOSTTY_TERMINAL_OPT_WRITE_PTY: GhosttyTerminalOption = 2;
pub const GHOSTTY_TERMINAL_OPT_TITLE_CHANGED: GhosttyTerminalOption = 6;
pub const GHOSTTY_TERMINAL_OPT_TITLE: GhosttyTerminalOption = 10;
pub const GHOSTTY_TERMINAL_OPT_PWD: GhosttyTerminalOption = 11;
pub const GHOSTTY_TERMINAL_OPT_PWD_CHANGED: GhosttyTerminalOption = 26;
pub const GHOSTTY_TERMINAL_OPT_DESKTOP_NOTIFICATION: GhosttyTerminalOption = 30;
pub const GHOSTTY_TERMINAL_OPT_PROGRESS_REPORT: GhosttyTerminalOption = 31;
pub const GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES: GhosttyTerminalOption = 28;
pub const GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES: GhosttyTerminalOption = 29;
pub const GHOSTTY_TERMINAL_OPT_MODE: GhosttyTerminalOption = 35;
pub const GHOSTTY_TERMINAL_OPT_SEMANTIC_PROMPT: GhosttyTerminalOption = 43;
pub const GHOSTTY_TERMINAL_OPT_RESET: GhosttyTerminalOption = 44;
pub const GHOSTTY_TERMINAL_OPT_PROGRAM_STATUS: GhosttyTerminalOption = 47;

pub type GhosttyProgramStatusState = c_int;
pub const GHOSTTY_PROGRAM_STATUS_STATE_IDLE: GhosttyProgramStatusState = 0;
pub const GHOSTTY_PROGRAM_STATUS_STATE_WORKING: GhosttyProgramStatusState = 1;
pub const GHOSTTY_PROGRAM_STATUS_STATE_DONE: GhosttyProgramStatusState = 2;
pub const GHOSTTY_PROGRAM_STATUS_STATE_BLOCKED: GhosttyProgramStatusState = 3;
pub const GHOSTTY_PROGRAM_STATUS_STATE_ERROR: GhosttyProgramStatusState = 4;
pub const GHOSTTY_PROGRAM_STATUS_STATE_CLEAR: GhosttyProgramStatusState = 5;

pub type GhosttyProgramStatusKind = c_int;
pub const GHOSTTY_PROGRAM_STATUS_KIND_NONE: GhosttyProgramStatusKind = 0;
pub const GHOSTTY_PROGRAM_STATUS_KIND_PERMISSION: GhosttyProgramStatusKind = 1;
pub const GHOSTTY_PROGRAM_STATUS_KIND_QUESTION: GhosttyProgramStatusKind = 2;
pub const GHOSTTY_PROGRAM_STATUS_KIND_AUTH: GhosttyProgramStatusKind = 3;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyTerminalProgramStatus {
    pub state: GhosttyProgramStatusState,
    pub kind: GhosttyProgramStatusKind,
    pub progress: i8,
    pub id: GhosttyString,
    pub app: GhosttyString,
    pub title: GhosttyString,
    pub message: GhosttyString,
}

pub type GhosttySemanticPromptKind = c_int;
pub const GHOSTTY_SEMANTIC_PROMPT_INVALID: GhosttySemanticPromptKind = 0;
pub const GHOSTTY_SEMANTIC_PROMPT_PROMPT_START: GhosttySemanticPromptKind = 1;
pub const GHOSTTY_SEMANTIC_PROMPT_INPUT_START: GhosttySemanticPromptKind = 2;
pub const GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START: GhosttySemanticPromptKind = 3;
pub const GHOSTTY_SEMANTIC_PROMPT_COMMAND_END: GhosttySemanticPromptKind = 4;

pub type GhosttySemanticPromptPromptKind = c_int;
pub const GHOSTTY_SEMANTIC_PROMPT_PROMPT_PRIMARY: GhosttySemanticPromptPromptKind = 0;
pub const GHOSTTY_SEMANTIC_PROMPT_PROMPT_RIGHT: GhosttySemanticPromptPromptKind = 1;
pub const GHOSTTY_SEMANTIC_PROMPT_PROMPT_CONTINUATION: GhosttySemanticPromptPromptKind = 2;
pub const GHOSTTY_SEMANTIC_PROMPT_PROMPT_SECONDARY: GhosttySemanticPromptPromptKind = 3;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyTerminalSemanticPrompt {
    pub kind: GhosttySemanticPromptKind,
    pub prompt_kind: GhosttySemanticPromptPromptKind,
    pub has_exit_code: bool,
    pub exit_code: i32,
    pub command: GhosttyString,
    pub error: GhosttyString,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyTerminalDesktopNotification {
    pub title: GhosttyString,
    pub body: GhosttyString,
}

pub type GhosttyTerminalProgressState = c_int;
pub const GHOSTTY_TERMINAL_PROGRESS_STATE_REMOVE: GhosttyTerminalProgressState = 0;
pub const GHOSTTY_TERMINAL_PROGRESS_STATE_SET: GhosttyTerminalProgressState = 1;
pub const GHOSTTY_TERMINAL_PROGRESS_STATE_ERROR: GhosttyTerminalProgressState = 2;
pub const GHOSTTY_TERMINAL_PROGRESS_STATE_INDETERMINATE: GhosttyTerminalProgressState = 3;
pub const GHOSTTY_TERMINAL_PROGRESS_STATE_PAUSE: GhosttyTerminalProgressState = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GhosttyTerminalProgressReport {
    pub state: GhosttyTerminalProgressState,
    pub progress: i8,
}

pub type GhosttyTerminalData = c_int;
pub const GHOSTTY_TERMINAL_DATA_COLS: GhosttyTerminalData = 1;
pub const GHOSTTY_TERMINAL_DATA_ROWS: GhosttyTerminalData = 2;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_X: GhosttyTerminalData = 3;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_Y: GhosttyTerminalData = 4;
pub const GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN: GhosttyTerminalData = 6;
pub const GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE: GhosttyTerminalData = 7;
pub const GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS: GhosttyTerminalData = 8;
pub const GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING: GhosttyTerminalData = 11;
pub const GHOSTTY_TERMINAL_DATA_TITLE: GhosttyTerminalData = 12;
pub const GHOSTTY_TERMINAL_DATA_PWD: GhosttyTerminalData = 13;
pub const GHOSTTY_TERMINAL_DATA_TOTAL_ROWS: GhosttyTerminalData = 14;
pub const GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS: GhosttyTerminalData = 15;
pub const GHOSTTY_TERMINAL_DATA_MODE: GhosttyTerminalData = 37;
pub const GHOSTTY_TERMINAL_DATA_MEMORY_USAGE: GhosttyTerminalData = 42;

pub type GhosttyTerminalCompressionMode = c_int;
pub const GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL: GhosttyTerminalCompressionMode = 0;
pub const GHOSTTY_TERMINAL_COMPRESSION_MODE_FULL: GhosttyTerminalCompressionMode = 1;

pub type GhosttyTerminalCompressionResult = c_int;
pub const GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED: GhosttyTerminalCompressionResult = 0;
pub const GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING: GhosttyTerminalCompressionResult = 1;
pub const GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE: GhosttyTerminalCompressionResult = 2;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GhosttyTerminalMemoryUsage {
    pub size: usize,
    pub compression_supported: bool,
    pub primary_pages: u64,
    pub primary_virtual_bytes: u64,
    pub primary_resident_bytes: u64,
    pub primary_compressed_pages: u64,
    pub primary_compressed_bytes: u64,
    pub primary_image_bytes: u64,
    pub alternate_pages: u64,
    pub alternate_virtual_bytes: u64,
    pub alternate_resident_bytes: u64,
    pub alternate_compressed_pages: u64,
    pub alternate_compressed_bytes: u64,
    pub alternate_image_bytes: u64,
}

pub type GhosttyFormatterFormat = c_int;
pub const GHOSTTY_FORMATTER_FORMAT_PLAIN: GhosttyFormatterFormat = 0;
pub const GHOSTTY_FORMATTER_FORMAT_VT: GhosttyFormatterFormat = 1;
pub const GHOSTTY_FORMATTER_FORMAT_HTML: GhosttyFormatterFormat = 2;

pub type GhosttyFormatterOption = c_int;
pub const GHOSTTY_FORMATTER_OPT_EMIT: GhosttyFormatterOption = 1;
pub const GHOSTTY_FORMATTER_OPT_UNWRAP: GhosttyFormatterOption = 2;
pub const GHOSTTY_FORMATTER_OPT_TRIM: GhosttyFormatterOption = 3;
pub const GHOSTTY_FORMATTER_OPT_SELECTION: GhosttyFormatterOption = 4;
pub const GHOSTTY_FORMATTER_OPT_EXTRAS: GhosttyFormatterOption = 5;

pub type GhosttyFormatterExtras = u32;
pub const GHOSTTY_FORMATTER_EXTRAS_NONE: GhosttyFormatterExtras = 0;
pub const GHOSTTY_FORMATTER_EXTRA_PALETTE: GhosttyFormatterExtras = 1 << 0;
pub const GHOSTTY_FORMATTER_EXTRA_MODES: GhosttyFormatterExtras = 1 << 1;
pub const GHOSTTY_FORMATTER_EXTRA_SCROLLING_REGION: GhosttyFormatterExtras = 1 << 2;
pub const GHOSTTY_FORMATTER_EXTRA_TABSTOPS: GhosttyFormatterExtras = 1 << 3;
pub const GHOSTTY_FORMATTER_EXTRA_PWD: GhosttyFormatterExtras = 1 << 4;
pub const GHOSTTY_FORMATTER_EXTRA_KEYBOARD: GhosttyFormatterExtras = 1 << 5;
pub const GHOSTTY_FORMATTER_EXTRA_CURSOR: GhosttyFormatterExtras = 1 << 6;
pub const GHOSTTY_FORMATTER_EXTRA_STYLE: GhosttyFormatterExtras = 1 << 7;
pub const GHOSTTY_FORMATTER_EXTRA_HYPERLINK: GhosttyFormatterExtras = 1 << 8;
pub const GHOSTTY_FORMATTER_EXTRA_PROTECTION: GhosttyFormatterExtras = 1 << 9;
pub const GHOSTTY_FORMATTER_EXTRA_KITTY_KEYBOARD: GhosttyFormatterExtras = 1 << 10;
pub const GHOSTTY_FORMATTER_EXTRA_CHARSETS: GhosttyFormatterExtras = 1 << 11;
pub const GHOSTTY_FORMATTER_EXTRAS_ALL: GhosttyFormatterExtras = 0xFFF;

#[repr(C)]
pub struct GhosttyRenderStateOpaque {
    _private: [u8; 0],
}
pub type GhosttyRenderState = *mut GhosttyRenderStateOpaque;

pub type GhosttyRenderStateData = c_int;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_VISUAL_STYLE: GhosttyRenderStateData = 10;
pub const GHOSTTY_RENDER_STATE_DATA_CURSOR_BLINKING: GhosttyRenderStateData = 12;

pub type GhosttyCursorStyle = c_int;
pub const GHOSTTY_CURSOR_STYLE_BAR: GhosttyCursorStyle = 0;
pub const GHOSTTY_CURSOR_STYLE_BLOCK: GhosttyCursorStyle = 1;
pub const GHOSTTY_CURSOR_STYLE_UNDERLINE: GhosttyCursorStyle = 2;
pub const GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW: GhosttyCursorStyle = 3;

pub type GhosttyTerminalWritePtyFn =
    extern "C" fn(terminal: GhosttyTerminal, userdata: *mut c_void, data: *const u8, len: usize);
pub type GhosttyTerminalTitleChangedFn =
    extern "C" fn(terminal: GhosttyTerminal, userdata: *mut c_void);
pub type GhosttyTerminalPwdChangedFn =
    extern "C" fn(terminal: GhosttyTerminal, userdata: *mut c_void);
pub type GhosttyTerminalDesktopNotificationFn = extern "C" fn(
    terminal: GhosttyTerminal,
    userdata: *mut c_void,
    notification: *const GhosttyTerminalDesktopNotification,
);
pub type GhosttyTerminalProgressReportFn = extern "C" fn(
    terminal: GhosttyTerminal,
    userdata: *mut c_void,
    report: *const GhosttyTerminalProgressReport,
);
pub type GhosttyTerminalSemanticPromptFn = extern "C" fn(
    terminal: GhosttyTerminal,
    userdata: *mut c_void,
    event: *const GhosttyTerminalSemanticPrompt,
);
pub type GhosttyTerminalProgramStatusFn = extern "C" fn(
    terminal: GhosttyTerminal,
    userdata: *mut c_void,
    report: *const GhosttyTerminalProgramStatus,
);
pub type GhosttyTerminalResetFn = extern "C" fn(terminal: GhosttyTerminal, userdata: *mut c_void);

extern "C" {
    pub fn ghostty_version() -> *const c_char;
    pub fn ghostty_free(allocator: *const GhosttyAllocator, ptr: *mut u8, len: usize);

    pub fn ghostty_terminal_new(
        allocator: *const GhosttyAllocator,
        terminal: *mut GhosttyTerminal,
        cols: u16,
        rows: u16,
    ) -> GhosttyResult;
    pub fn ghostty_terminal_free(terminal: GhosttyTerminal);
    pub fn ghostty_terminal_reset(terminal: GhosttyTerminal);
    pub fn ghostty_terminal_resize(
        terminal: GhosttyTerminal,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> GhosttyResult;
    pub fn ghostty_terminal_set(
        terminal: GhosttyTerminal,
        option: GhosttyTerminalOption,
        value: *const c_void,
    ) -> GhosttyResult;
    pub fn ghostty_terminal_get(
        terminal: GhosttyTerminal,
        data: GhosttyTerminalData,
        out: *mut c_void,
    ) -> GhosttyResult;
    pub fn ghostty_terminal_vt_write(terminal: GhosttyTerminal, data: *const u8, len: usize);
    pub fn ghostty_terminal_grid_ref(
        terminal: GhosttyTerminal,
        point: GhosttyPoint,
        out_ref: *mut GhosttyGridRef,
    ) -> GhosttyResult;
    pub fn ghostty_terminal_grid_ref_track(
        terminal: GhosttyTerminal,
        point: GhosttyPoint,
        out_ref: *mut GhosttyTrackedGridRef,
    ) -> GhosttyResult;
    pub fn ghostty_tracked_grid_ref_free(ref_handle: GhosttyTrackedGridRef);
    pub fn ghostty_tracked_grid_ref_has_value(ref_handle: GhosttyTrackedGridRef) -> bool;
    pub fn ghostty_tracked_grid_ref_point(
        ref_handle: GhosttyTrackedGridRef,
        tag: GhosttyPointTag,
        out_point: *mut GhosttyPointCoordinate,
    ) -> GhosttyResult;
    pub fn ghostty_tracked_grid_ref_set(
        ref_handle: GhosttyTrackedGridRef,
        terminal: GhosttyTerminal,
        point: GhosttyPoint,
    ) -> GhosttyResult;

    pub fn ghostty_formatter_terminal_new(
        allocator: *const GhosttyAllocator,
        formatter: *mut GhosttyFormatter,
        terminal: GhosttyTerminal,
    ) -> GhosttyResult;
    pub fn ghostty_formatter_set(
        formatter: GhosttyFormatter,
        option: GhosttyFormatterOption,
        value: *const c_void,
    ) -> GhosttyResult;
    pub fn ghostty_formatter_format_alloc(
        formatter: GhosttyFormatter,
        allocator: *const GhosttyAllocator,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
    ) -> GhosttyResult;
    pub fn ghostty_formatter_free(formatter: GhosttyFormatter);

    pub fn ghostty_render_state_new(
        allocator: *const GhosttyAllocator,
        state: *mut GhosttyRenderState,
    ) -> GhosttyResult;
    pub fn ghostty_render_state_free(state: GhosttyRenderState);
    pub fn ghostty_render_state_update(
        state: GhosttyRenderState,
        terminal: GhosttyTerminal,
    ) -> GhosttyResult;
    pub fn ghostty_render_state_get(
        state: GhosttyRenderState,
        data: GhosttyRenderStateData,
        out: *mut c_void,
    ) -> GhosttyResult;

    pub fn ghostty_terminal_compress(
        terminal: GhosttyTerminal,
        mode: GhosttyTerminalCompressionMode,
        out_result: *mut GhosttyTerminalCompressionResult,
    ) -> GhosttyResult;

    pub fn ghostty_snapshot_encode_alloc(
        terminal: GhosttyTerminal,
        allocator: *const GhosttyAllocator,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
    ) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_new_buf(
        allocator: *const GhosttyAllocator,
        decoder: *mut GhosttySnapshotDecoder,
        ptr: *const u8,
        len: usize,
    ) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_ready(
        decoder: GhosttySnapshotDecoder,
        terminal: *mut GhosttyTerminal,
    ) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_next(decoder: GhosttySnapshotDecoder) -> GhosttyResult;
    pub fn ghostty_snapshot_decoder_free(decoder: GhosttySnapshotDecoder);
}

#[cfg(test)]
mod abi_tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn frozen_64bit_struct_sizes_match_libghostty_headers() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<GhosttyGridRef>(), 16);
            assert_eq!(size_of::<GhosttySelection>(), 40);
            assert_eq!(size_of::<GhosttyString>(), 16);
            assert_eq!(size_of::<GhosttyTerminalModeConfig>(), 4);
            assert_eq!(size_of::<GhosttyPoint>(), 24);
            assert_eq!(size_of::<GhosttyTerminalDesktopNotification>(), 32);
            assert_eq!(size_of::<GhosttyTerminalProgressReport>(), 8);
            assert_eq!(size_of::<GhosttyTerminalProgramStatus>(), 80);
            assert_eq!(size_of::<GhosttyTerminalSemanticPrompt>(), 48);
        }
    }
}
