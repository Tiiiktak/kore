//! C callback bridge and OSC/line-formatting helpers for `GhosttyVtEngine`.

use std::ffi::c_void;

use crate::sys::{
    ghostty_terminal_get, GhosttyString, GhosttyTerminal, GHOSTTY_SUCCESS,
    GHOSTTY_TERMINAL_DATA_PWD, GHOSTTY_TERMINAL_DATA_TITLE,
};

const MAX_PENDING_REPLIES: usize = 32;
pub(crate) const MAX_TITLE_CHARS: usize = 200;
pub(crate) const MAX_CWD_CHARS: usize = 400;

pub(crate) struct CallbackState {
    pub(crate) replies: Vec<Vec<u8>>,
    pub(crate) title: String,
    pub(crate) cwd: String,
}

impl CallbackState {
    pub(crate) fn new() -> Self {
        Self {
            replies: Vec::new(),
            title: String::new(),
            cwd: String::new(),
        }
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
