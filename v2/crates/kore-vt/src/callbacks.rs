//! C callback bridge and OSC/line-formatting helpers for `GhosttyVtEngine`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::time::{SystemTime, UNIX_EPOCH};

use kore_proto::terminal_event::{
    DesktopNotificationEvent, ProgramStatusEvent, ProgramStatusRecord, ProgressEvent,
    ProgressState, SemanticPromptEvent, SemanticPromptKind, SemanticPromptPromptKind,
    TerminalMetadataEvent,
};

use crate::sys::{
    ghostty_terminal_get, GhosttyString, GhosttyTerminal, GhosttyTerminalDesktopNotification,
    GhosttyTerminalProgramStatus, GhosttyTerminalProgressReport, GhosttyTerminalSemanticPrompt,
    GHOSTTY_PROGRAM_STATUS_KIND_AUTH, GHOSTTY_PROGRAM_STATUS_KIND_PERMISSION,
    GHOSTTY_PROGRAM_STATUS_KIND_QUESTION, GHOSTTY_PROGRAM_STATUS_STATE_BLOCKED,
    GHOSTTY_PROGRAM_STATUS_STATE_CLEAR, GHOSTTY_PROGRAM_STATUS_STATE_DONE,
    GHOSTTY_PROGRAM_STATUS_STATE_ERROR, GHOSTTY_PROGRAM_STATUS_STATE_IDLE,
    GHOSTTY_PROGRAM_STATUS_STATE_WORKING, GHOSTTY_SEMANTIC_PROMPT_COMMAND_END,
    GHOSTTY_SEMANTIC_PROMPT_INPUT_START, GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START,
    GHOSTTY_SEMANTIC_PROMPT_PROMPT_CONTINUATION, GHOSTTY_SEMANTIC_PROMPT_PROMPT_RIGHT,
    GHOSTTY_SEMANTIC_PROMPT_PROMPT_SECONDARY, GHOSTTY_SEMANTIC_PROMPT_PROMPT_START,
    GHOSTTY_SUCCESS, GHOSTTY_TERMINAL_DATA_PWD, GHOSTTY_TERMINAL_DATA_TITLE,
    GHOSTTY_TERMINAL_PROGRESS_STATE_ERROR, GHOSTTY_TERMINAL_PROGRESS_STATE_INDETERMINATE,
    GHOSTTY_TERMINAL_PROGRESS_STATE_PAUSE, GHOSTTY_TERMINAL_PROGRESS_STATE_REMOVE,
    GHOSTTY_TERMINAL_PROGRESS_STATE_SET,
};

const MAX_PENDING_REPLIES: usize = 32;
const MAX_PENDING_EVENTS: usize = 256;
pub(crate) const MAX_TITLE_CHARS: usize = 200;
pub(crate) const MAX_CWD_CHARS: usize = 400;
const MAX_EVENT_ID_CHARS: usize = 128;
const MAX_EVENT_APP_CHARS: usize = 64;
const MAX_EVENT_TITLE_CHARS: usize = 256;
const MAX_EVENT_MESSAGE_CHARS: usize = 1024;
const MAX_EVENT_COMMAND_CHARS: usize = 4096;
const MAX_NOTIFICATION_TITLE_CHARS: usize = 256;
const MAX_NOTIFICATION_BODY_CHARS: usize = 2048;

pub(crate) struct CallbackState {
    pub(crate) replies: Vec<Vec<u8>>,
    pub(crate) events: VecDeque<TerminalMetadataEvent>,
    pub(crate) title: String,
    pub(crate) cwd: String,
    pub(crate) reset_seen: bool,
}

impl CallbackState {
    pub(crate) fn new() -> Self {
        Self {
            replies: Vec::new(),
            events: VecDeque::new(),
            title: String::new(),
            cwd: String::new(),
            reset_seen: false,
        }
    }

    pub(crate) fn push_event(&mut self, event: TerminalMetadataEvent) {
        if self.events.len() >= MAX_PENDING_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
}

pub(crate) extern "C" fn on_write_pty(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    if userdata.is_null() || data.is_null() || len == 0 {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    if state.replies.len() < MAX_PENDING_REPLIES {
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        state.replies.push(bytes.to_vec());
    }
}

pub(crate) extern "C" fn on_title_changed(terminal: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    let mut gs = GhosttyString::default();
    let rc = unsafe {
        ghostty_terminal_get(
            terminal,
            GHOSTTY_TERMINAL_DATA_TITLE,
            (&mut gs as *mut GhosttyString).cast(),
        )
    };
    if rc == GHOSTTY_SUCCESS && !gs.ptr.is_null() && gs.len > 0 {
        let raw = unsafe { std::slice::from_raw_parts(gs.ptr, gs.len) };
        state.title = String::from_utf8_lossy(raw)
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect();
    } else {
        state.title.clear();
    }
}

pub(crate) extern "C" fn on_pwd_changed(terminal: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    let mut gs = GhosttyString::default();
    let rc = unsafe {
        ghostty_terminal_get(
            terminal,
            GHOSTTY_TERMINAL_DATA_PWD,
            (&mut gs as *mut GhosttyString).cast(),
        )
    };
    if rc == GHOSTTY_SUCCESS && !gs.ptr.is_null() && gs.len > 0 {
        let raw = unsafe { std::slice::from_raw_parts(gs.ptr, gs.len) };
        let text = String::from_utf8_lossy(raw);
        let decoded = decode_pwd(&text);
        state.cwd = decoded.chars().take(MAX_CWD_CHARS).collect();
    } else {
        state.cwd.clear();
    }
}

pub(crate) extern "C" fn on_reset(_terminal: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    state.title.clear();
    state.cwd.clear();
    state.events.clear();
    state.reset_seen = true;
}

unsafe fn ghostty_string_lossy(value: GhosttyString, max_chars: usize) -> String {
    if value.ptr.is_null() || value.len == 0 {
        return String::new();
    }
    let raw = unsafe { std::slice::from_raw_parts(value.ptr, value.len) };
    String::from_utf8_lossy(raw)
        .chars()
        .take(max_chars)
        .collect()
}

fn program_status_state(value: crate::sys::GhosttyProgramStatusState) -> &'static str {
    match value {
        GHOSTTY_PROGRAM_STATUS_STATE_IDLE => "idle",
        GHOSTTY_PROGRAM_STATUS_STATE_WORKING => "working",
        GHOSTTY_PROGRAM_STATUS_STATE_DONE => "done",
        GHOSTTY_PROGRAM_STATUS_STATE_BLOCKED => "blocked",
        GHOSTTY_PROGRAM_STATUS_STATE_ERROR => "error",
        GHOSTTY_PROGRAM_STATUS_STATE_CLEAR => "clear",
        _ => "error",
    }
}

fn program_status_kind(value: crate::sys::GhosttyProgramStatusKind) -> &'static str {
    match value {
        GHOSTTY_PROGRAM_STATUS_KIND_PERMISSION => "permission",
        GHOSTTY_PROGRAM_STATUS_KIND_QUESTION => "question",
        GHOSTTY_PROGRAM_STATUS_KIND_AUTH => "auth",
        _ => "none",
    }
}

fn semantic_prompt_kind(value: crate::sys::GhosttySemanticPromptKind) -> SemanticPromptKind {
    match value {
        GHOSTTY_SEMANTIC_PROMPT_PROMPT_START => SemanticPromptKind::PromptStart,
        GHOSTTY_SEMANTIC_PROMPT_INPUT_START => SemanticPromptKind::InputStart,
        GHOSTTY_SEMANTIC_PROMPT_OUTPUT_START => SemanticPromptKind::OutputStart,
        GHOSTTY_SEMANTIC_PROMPT_COMMAND_END => SemanticPromptKind::CommandEnd,
        _ => SemanticPromptKind::PromptStart,
    }
}

fn semantic_prompt_prompt_kind(
    value: crate::sys::GhosttySemanticPromptPromptKind,
) -> SemanticPromptPromptKind {
    match value {
        GHOSTTY_SEMANTIC_PROMPT_PROMPT_RIGHT => SemanticPromptPromptKind::Right,
        GHOSTTY_SEMANTIC_PROMPT_PROMPT_CONTINUATION => SemanticPromptPromptKind::Continuation,
        GHOSTTY_SEMANTIC_PROMPT_PROMPT_SECONDARY => SemanticPromptPromptKind::Secondary,
        _ => SemanticPromptPromptKind::Primary,
    }
}

fn progress_state(value: crate::sys::GhosttyTerminalProgressState) -> ProgressState {
    match value {
        GHOSTTY_TERMINAL_PROGRESS_STATE_REMOVE => ProgressState::Remove,
        GHOSTTY_TERMINAL_PROGRESS_STATE_SET => ProgressState::Set,
        GHOSTTY_TERMINAL_PROGRESS_STATE_ERROR => ProgressState::Error,
        GHOSTTY_TERMINAL_PROGRESS_STATE_INDETERMINATE => ProgressState::Indeterminate,
        GHOSTTY_TERMINAL_PROGRESS_STATE_PAUSE => ProgressState::Pause,
        _ => ProgressState::Remove,
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) extern "C" fn on_program_status(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    report: *const GhosttyTerminalProgramStatus,
) {
    if userdata.is_null() || report.is_null() {
        return;
    }
    let report = unsafe { &*report };
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    let record = ProgramStatusRecord {
        id: unsafe { ghostty_string_lossy(report.id, MAX_EVENT_ID_CHARS) },
        state: program_status_state(report.state).to_string(),
        kind: program_status_kind(report.kind).to_string(),
        progress: report.progress,
        app: unsafe { ghostty_string_lossy(report.app, MAX_EVENT_APP_CHARS) },
        title: unsafe { ghostty_string_lossy(report.title, MAX_EVENT_TITLE_CHARS) },
        message: unsafe { ghostty_string_lossy(report.message, MAX_EVENT_MESSAGE_CHARS) },
        updated_at: unix_now(),
        // The VT has no stream position; the PTY pump stamps it on emit.
        seq: 0,
    };
    state.push_event(TerminalMetadataEvent::ProgramStatus(ProgramStatusEvent {
        record,
    }));
}

pub(crate) extern "C" fn on_semantic_prompt(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    event: *const GhosttyTerminalSemanticPrompt,
) {
    if userdata.is_null() || event.is_null() {
        return;
    }
    let event = unsafe { &*event };
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    state.push_event(TerminalMetadataEvent::SemanticPrompt(SemanticPromptEvent {
        kind: semantic_prompt_kind(event.kind),
        prompt_kind: semantic_prompt_prompt_kind(event.prompt_kind),
        has_exit_code: event.has_exit_code,
        exit_code: event.exit_code,
        command: unsafe { ghostty_string_lossy(event.command, MAX_EVENT_COMMAND_CHARS) },
        error: unsafe { ghostty_string_lossy(event.error, MAX_EVENT_MESSAGE_CHARS) },
    }));
}

pub(crate) extern "C" fn on_desktop_notification(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    notification: *const GhosttyTerminalDesktopNotification,
) {
    if userdata.is_null() || notification.is_null() {
        return;
    }
    let notification = unsafe { &*notification };
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    let title = unsafe { ghostty_string_lossy(notification.title, MAX_NOTIFICATION_TITLE_CHARS) };
    let body = unsafe { ghostty_string_lossy(notification.body, MAX_NOTIFICATION_BODY_CHARS) };
    // libghostty-vt normalizes both OSC 9 and OSC 777 into this callback.
    // OSC 9 carries only a body; OSC 777 carries title + body.
    let source = if title.is_empty() { "osc9" } else { "osc777" };
    state.push_event(TerminalMetadataEvent::Notification(
        DesktopNotificationEvent {
            source: source.to_string(),
            title,
            body,
        },
    ));
}

pub(crate) extern "C" fn on_progress_report(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    report: *const GhosttyTerminalProgressReport,
) {
    if userdata.is_null() || report.is_null() {
        return;
    }
    let report = unsafe { &*report };
    let state = unsafe { &mut *(userdata as *mut CallbackState) };
    state.push_event(TerminalMetadataEvent::Progress(ProgressEvent {
        state: progress_state(report.state),
        progress: report.progress,
    }));
}

pub(crate) fn split_formatted_lines(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    raw.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line).to_string())
        .collect()
}

pub(crate) fn trim_trailing_empty_lines(lines: &mut Vec<String>) {
    while lines
        .last()
        .is_some_and(|l| l.is_empty() || l == "\x1b[0m" || l == "\x1b[m")
    {
        lines.pop();
    }
}

pub(crate) fn trim_trailing_plain_spaces(s: &str) -> String {
    s.trim_end_matches(' ').to_string()
}

fn decode_pwd(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("file://") {
        if let Some(idx) = rest.find('/') {
            return pct_decode(&rest[idx..]);
        }
    }
    raw.to_string()
}

fn pct_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
