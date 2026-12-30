//! Terminal metadata events emitted by the VT engine and carried by `TERM_EVENT`.

use std::collections::VecDeque;

use serde::{Deserialize, Deserializer, Serialize};

fn default_progress() -> i8 {
    -1
}

/// Process identity attached to OSC 7501 / OSC 7577 records (matches Rex `owner`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessOwner {
    pub pid: u32,
    pub name: String,
}

/// Format a Unix timestamp in seconds as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_rfc3339_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Rex-aligned wire representation of an OSC 7501 program status record
/// (`program_status_changed` / `GET /api/v2/blocks/:id/program-status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RexProgramStatusRecord {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effective_app: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub msg: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<ProcessOwner>,
}

/// Delta produced when applying an OSC 7501 event to `ProgramStatusState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramStatusDelta {
    Changed {
        id: String,
        record: RexProgramStatusRecord,
        evicted_ids: Vec<String>,
    },
    Removed {
        ids: Vec<String>,
        reason: &'static str,
    },
    Unchanged,
}

/// OSC 7501 program status record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusRecord {
    pub id: String,
    #[serde(default = "default_program_status_state")]
    pub state: String,
    #[serde(default = "default_program_status_kind")]
    pub kind: String,
    #[serde(default = "default_progress")]
    pub progress: i8,
    pub app: String,
    pub title: String,
    pub message: String,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub seq: u64,
}

fn default_program_status_state() -> String {
    "idle".into()
}

fn default_program_status_kind() -> String {
    "none".into()
}

/// Current semantic prompt phase reported by OSC 133.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticPromptKind {
    PromptStart,
    InputStart,
    OutputStart,
    CommandEnd,
}

/// Which prompt an OSC 133 `prompt_start` event belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticPromptPromptKind {
    Primary,
    Right,
    Continuation,
    Secondary,
}

/// OSC 7501 program status report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusEvent {
    pub record: ProgramStatusRecord,
}

impl ProgramStatusEvent {
    pub fn clear(id: impl Into<String>, updated_at: u64) -> Self {
        Self {
            record: ProgramStatusRecord {
                id: id.into(),
                state: "clear".into(),
                kind: "none".into(),
                progress: -1,
                app: String::new(),
                title: String::new(),
                message: String::new(),
                updated_at,
                seq: 0,
            },
        }
    }
}

/// OSC 133 semantic prompt event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticPromptEvent {
    pub kind: SemanticPromptKind,
    pub prompt_kind: SemanticPromptPromptKind,
    pub has_exit_code: bool,
    pub exit_code: i32,
    pub command: String,
    #[serde(default)]
    pub error: String,
}

/// Maximum bytes kept while parsing one OSC 133 payload (matches the previous
/// kore-pty scanner limit).
pub const OSC_133_MAX_PAYLOAD_BYTES: usize = 4096;
/// Maximum bytes of typed input captured between `133;B` and `133;C`.
pub const OSC_133_MAX_INPUT_BYTES: usize = 4096;
/// Capacity of the per-block structured command record ring.
pub const COMMAND_RECORD_RING_CAPACITY: usize = 200;
/// Capacity of the legacy completed-command list exposed as `history`.
pub const COMMAND_HISTORY_LEGACY_CAPACITY: usize = 64;
/// Provenance value recorded in every [`CommandRecord`].
pub const COMMAND_SOURCE_OSC133: &str = "osc133";
/// Trust classification recorded in every [`CommandRecord`]: command lines
/// observed in terminal output are attacker-controllable and never trusted.
pub const COMMAND_TRUST_UNTRUSTED_TERMINAL_OUTPUT: &str = "untrusted_terminal_output";

/// Parse one OSC 133 payload (the bytes after `ESC ]` and before the BEL / ST
/// terminator, e.g. `133;A`, `133;A;k=r`, `133;C;cmdline=ls`, `133;D;0`).
///
/// This is the single authoritative OSC 133 syntax parser for Kore:
/// `kore-vt` uses [`Osc133Parser`] to turn output bytes into
/// [`SemanticPromptEvent`]s and `kore-pty` uses [`Osc133CommandTracker`] to
/// turn those events into command history. Returns `None` for unknown markers
/// or non-133 payloads.
pub fn parse_osc133_payload(payload: &str) -> Option<SemanticPromptEvent> {
    let rest = payload.strip_prefix("133;")?;
    let mut parts = rest.split(';');
    let marker = parts.next()?;
    let kind = match marker {
        "A" => SemanticPromptKind::PromptStart,
        "B" => SemanticPromptKind::InputStart,
        "C" => SemanticPromptKind::OutputStart,
        "D" => SemanticPromptKind::CommandEnd,
        _ => return None,
    };
    let mut event = SemanticPromptEvent {
        kind,
        prompt_kind: SemanticPromptPromptKind::Primary,
        has_exit_code: false,
        exit_code: 0,
        command: String::new(),
        error: String::new(),
    };
    match kind {
        SemanticPromptKind::PromptStart => {
            // Ghostty only recognizes the single-letter prompt kinds (`k=p|r|s|c`).
            for part in parts {
                if let Some(k) = part.strip_prefix("k=") {
                    event.prompt_kind = match k {
                        "r" => SemanticPromptPromptKind::Right,
                        "s" => SemanticPromptPromptKind::Secondary,
                        "c" => SemanticPromptPromptKind::Continuation,
                        _ => SemanticPromptPromptKind::Primary,
                    };
                    break;
                }
            }
        }
        SemanticPromptKind::InputStart => {}
        SemanticPromptKind::OutputStart => {
            event.command = parts
                .find_map(|part| {
                    part.strip_prefix("cmdline=")
                        .or_else(|| part.strip_prefix("cmdline_url="))
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                })
                .map(str::to_string)
                .unwrap_or_default();
        }
        SemanticPromptKind::CommandEnd => {
            let first = parts.next();
            if let Some(code) = first.and_then(|part| part.trim().parse::<i32>().ok()) {
                event.has_exit_code = true;
                event.exit_code = code;
            }
            for part in first.into_iter().chain(parts) {
                if let Some(err) = part.strip_prefix("err=") {
                    event.error = err.to_string();
                    break;
                }
            }
        }
    }
    Some(event)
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

/// Streaming OSC 133 parser/state machine for one terminal output stream.
///
/// Pure logic (no IO, no clock): [`feed`](Self::feed) raw PTY bytes and it
/// returns the [`SemanticPromptEvent`]s detected in order. It keeps the prompt
/// state across chunks and reconstructs the typed command line between
/// `133;B` (input start) and `133;C` (output/exec start) — ignoring CSI/OSC/ESC
/// sequences, applying backspace, and folding CR/LF into spaces — so the
/// `OutputStart` event carries `command` even when the shell does not send
/// `cmdline=...`.
///
/// The reconstruction models the shell's line-editor echo closely enough to
/// survive redraws: readline (bash bracketed paste) echoes the pasted text
/// once, then on Enter returns to column 0, skips the prompt width with
/// cursor-forward CSI, and re-emits the full line. Treating the echo as text on
/// a line buffer with a cursor (overwriting on re-emit, handling abbreviated
/// erase (`CSI K`), delete-char (`CSI P`), cursor up (`CSI A`), backspace and
/// standalone CR) records the line once instead of appending a duplicate copy.
///
/// Behavior notes:
/// * **Alt-screen**: OSC 133 markers are parsed identically regardless of
///   alternate-screen state; the parser is screen-agnostic.
/// * **Bracketed paste markers**: `CSI 200~` / `CSI 201~` are zero-width CSI
///   sequences and never appear in the captured command text.
/// * **Shells without OSC 133**: no events are emitted. Callers must fall back
///   to their own foreground-process / quiescence heuristics.
#[derive(Debug, Clone, Default)]
pub struct Osc133Parser {
    scan: Osc133ScanState,
    osc_buf: Vec<u8>,
    capturing_input: bool,
    /// Cursor-aware line buffer holding the echoed input line(s).
    input_lines: Vec<Vec<u8>>,
    input_line: usize,
    input_col: usize,
    /// Parameters gathered while scanning a CSI sequence.
    csi_buf: Vec<u8>,
    /// A `\r` was seen; its meaning (CRLF line break vs. redraw CR) depends on
    /// the next byte.
    pending_cr: bool,
    /// Just executed a standalone `\r` (cursor returned to column 0). Leading
    /// cursor-forward CSIs are the shell stepping over the prompt and must not
    /// move the logical input cursor.
    after_cr: bool,
}

const OSC_133_MAX_CSI_BYTES: usize = 64;

impl Osc133Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop any partial OSC or in-progress input capture (e.g. terminal reset).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether bytes are currently being captured as the typed command line.
    pub fn is_capturing_input(&self) -> bool {
        self.capturing_input
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<SemanticPromptEvent> {
        let mut events = Vec::new();
        for &b in bytes {
            if self.pending_cr {
                if b == b'\n' {
                    self.pending_cr = false;
                    if self.capturing_input {
                        self.break_input_line();
                    }
                    continue;
                }
                self.pending_cr = false;
                if self.capturing_input {
                    self.carriage_return();
                }
            }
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
                        self.csi_buf.clear();
                        self.scan = Osc133ScanState::Csi;
                    } else if b == 0x1b {
                        self.scan = Osc133ScanState::Esc;
                    } else {
                        self.scan = Osc133ScanState::Ground;
                    }
                }
                Osc133ScanState::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        if self.capturing_input {
                            let params = std::mem::take(&mut self.csi_buf);
                            self.apply_csi(&params, b);
                        } else {
                            self.csi_buf.clear();
                        }
                        self.scan = Osc133ScanState::Ground;
                    } else if self.csi_buf.len() < OSC_133_MAX_CSI_BYTES {
                        self.csi_buf.push(b);
                    }
                }
                Osc133ScanState::Osc => {
                    if b == 0x07 {
                        let raw = std::mem::take(&mut self.osc_buf);
                        self.handle_osc(&raw, &mut events);
                        self.scan = Osc133ScanState::Ground;
                    } else if b == 0x1b {
                        self.scan = Osc133ScanState::OscEsc;
                    } else if self.osc_buf.len() < OSC_133_MAX_PAYLOAD_BYTES {
                        self.osc_buf.push(b);
                    }
                }
                Osc133ScanState::OscEsc => {
                    if b == b'\\' {
                        let raw = std::mem::take(&mut self.osc_buf);
                        self.handle_osc(&raw, &mut events);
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
        events
    }

    fn begin_input_capture(&mut self) {
        self.capturing_input = true;
        self.input_lines.clear();
        self.input_lines.push(Vec::new());
        self.input_line = 0;
        self.input_col = 0;
        self.csi_buf.clear();
        self.pending_cr = false;
        self.after_cr = false;
    }

    fn clear_input_capture(&mut self) {
        self.input_lines.clear();
        self.input_line = 0;
        self.input_col = 0;
        self.csi_buf.clear();
        self.pending_cr = false;
        self.after_cr = false;
    }

    fn push_input_byte(&mut self, b: u8) {
        match b {
            0x08 | 0x7f => self.backspace(),
            b'\r' => self.pending_cr = true,
            b'\n' => self.break_input_line(),
            0x00..=0x07 | 0x0b..=0x0c | 0x0e..=0x1f => {}
            _ => self.write_input_byte(b),
        }
    }

    fn write_input_byte(&mut self, b: u8) {
        if self.input_lines.is_empty() {
            self.input_lines.push(Vec::new());
        }
        if self.input_line >= self.input_lines.len() {
            self.input_line = self.input_lines.len() - 1;
        }
        let total: usize = self.input_lines.iter().map(Vec::len).sum();
        let line = &mut self.input_lines[self.input_line];
        if self.input_col > line.len() {
            let pad = self.input_col - line.len();
            if total.saturating_add(pad) < OSC_133_MAX_INPUT_BYTES {
                line.resize(self.input_col, b' ');
            } else {
                self.input_col = line.len();
            }
        }
        if self.input_col < line.len() {
            line[self.input_col] = b;
            self.input_col += 1;
        } else if total < OSC_133_MAX_INPUT_BYTES {
            line.push(b);
            self.input_col += 1;
        } else {
            self.after_cr = false;
            return;
        }
        self.after_cr = false;
    }

    fn backspace(&mut self) {
        self.after_cr = false;
        let Some(line) = self.input_lines.get_mut(self.input_line) else {
            return;
        };
        let col = self.input_col.min(line.len());
        if col == 0 {
            self.input_col = 0;
            return;
        }
        let mut start = col - 1;
        while start > 0 && (line[start] & 0xc0) == 0x80 {
            start -= 1;
        }
        line.drain(start..col);
        self.input_col = start;
    }

    /// Standalone `\r`: the shell returned to column 0 to redraw the line.
    fn carriage_return(&mut self) {
        self.input_col = 0;
        self.after_cr = true;
    }

    /// CRLF (or bare LF): line break in the typed multi-line command. Existing
    /// behavior folds line breaks into single spaces when rendering the command.
    fn break_input_line(&mut self) {
        self.after_cr = false;
        if self.input_lines.is_empty() {
            self.input_lines.push(Vec::new());
        }
        if self.input_line + 1 < self.input_lines.len() {
            // Replayed multi-line redraw: reuse the existing continuation line
            // and overwrite it from column 0.
            self.input_line += 1;
        } else {
            self.input_lines.push(Vec::new());
            self.input_line = self.input_lines.len() - 1;
        }
        self.input_col = 0;
    }

    fn apply_csi(&mut self, params: &[u8], final_byte: u8) {
        let param = csi_first_param(params);
        let count = param.unwrap_or(1).max(1);
        match final_byte {
            // Cursor forward: after a redraw CR this steps over the prompt, so
            // it must not advance the logical input cursor.
            b'C' => {
                if !self.after_cr {
                    self.input_col = self.input_col.saturating_add(count);
                }
            }
            b'D' => {
                self.input_col = self.input_col.saturating_sub(count);
            }
            // Cursor up/previous line: readline positions at the start of the
            // first line before replaying the whole buffer.
            b'A' | b'F' => {
                self.input_line = self.input_line.saturating_sub(count);
                self.input_col = 0;
                self.after_cr = false;
            }
            b'B' => {
                let target = self.input_line.saturating_add(count);
                while self.input_lines.len() <= target {
                    self.input_lines.push(Vec::new());
                }
                self.input_line = target;
            }
            b'E' => {
                let target = self.input_line.saturating_add(count);
                while self.input_lines.len() <= target {
                    self.input_lines.push(Vec::new());
                }
                self.input_line = target;
                self.input_col = 0;
                self.after_cr = false;
            }
            // DCH: delete characters at the cursor (readline edit redraw).
            b'P' => self.delete_input_chars(count),
            // CHA column 1: cursor returns to the start of the current line
            // (subsequent CUF steps over the prompt), like a standalone CR.
            b'G' => {
                if param.unwrap_or(1) <= 1 {
                    self.carriage_return();
                }
            }
            // EL: erase in line (0 = to end, 1 = to start, 2 = whole line).
            b'K' => match param.unwrap_or(0) {
                0 => {
                    if let Some(line) = self.input_lines.get_mut(self.input_line) {
                        let col = self.input_col.min(line.len());
                        line.truncate(col);
                    }
                }
                2 | 3 => {
                    if let Some(line) = self.input_lines.get_mut(self.input_line) {
                        line.clear();
                    }
                    // Cursor stays put on a real terminal, but a full-line erase
                    // is a redraw reset for reconstruction.
                    self.input_col = 0;
                }
                _ => {}
            },
            // SGR, private modes (including bracketed paste 2004h/l and the
            // 200~/201~ paste markers via `~`), cursor absolute columns include
            // the unknown prompt width, and everything else: zero-width.
            _ => {}
        }
    }

    fn delete_input_chars(&mut self, count: usize) {
        let Some(line) = self.input_lines.get_mut(self.input_line) else {
            return;
        };
        let start = self.input_col.min(line.len());
        let mut end = start;
        let mut removed = 0;
        while end < line.len() && removed < count {
            end += 1;
            while end < line.len() && (line[end] & 0xc0) == 0x80 {
                end += 1;
            }
            removed += 1;
        }
        line.drain(start..end);
    }

    fn captured_command(&self) -> String {
        if self.input_lines.is_empty() {
            return String::new();
        }
        let mut bytes: Vec<u8> = Vec::new();
        for (i, line) in self.input_lines.iter().enumerate() {
            if i > 0 {
                let last_is_space = bytes.last().map(|&b| b == b' ').unwrap_or(true);
                if !line.is_empty() && !last_is_space {
                    bytes.push(b' ');
                }
            }
            bytes.extend_from_slice(line);
        }
        String::from_utf8_lossy(&bytes).trim().to_string()
    }

    fn handle_osc(&mut self, raw: &[u8], out: &mut Vec<SemanticPromptEvent>) {
        let Ok(text) = std::str::from_utf8(raw) else {
            return;
        };
        let Some(mut event) = parse_osc133_payload(text) else {
            return;
        };
        match event.kind {
            SemanticPromptKind::PromptStart => {
                self.capturing_input = false;
                self.clear_input_capture();
            }
            SemanticPromptKind::InputStart => {
                self.begin_input_capture();
            }
            SemanticPromptKind::OutputStart => {
                self.capturing_input = false;
                let captured = self.captured_command();
                self.clear_input_capture();
                if event.command.is_empty() {
                    event.command = captured;
                }
            }
            SemanticPromptKind::CommandEnd => {
                self.capturing_input = false;
                self.clear_input_capture();
            }
        }
        out.push(event);
    }
}

/// First numeric CSI parameter (before any `;`), ignoring leading private-mode
/// prefixes. `None` when absent (e.g. bare `CSI K`) or non-numeric.
fn csi_first_param(params: &[u8]) -> Option<usize> {
    let mut value: Option<usize> = None;
    for &b in params {
        if b.is_ascii_digit() {
            let digit = (b - b'0') as usize;
            value = Some(value.unwrap_or(0).saturating_mul(10).saturating_add(digit));
        } else if b == b';' {
            break;
        } else {
            return None;
        }
    }
    value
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

/// Structured, provenance-tagged record of one OSC 133 command lifecycle.
///
/// Terminal output is untrusted: any program in the block can print OSC 133
/// markers, so every record carries `untrusted: true` and
/// `trust: "untrusted_terminal_output"` and `source: "osc133"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRecord {
    /// Monotonic 0-based index of this command within the block.
    pub index: u64,
    /// Command line reconstructed from `cmdline=` or typed input between B and C.
    pub command: String,
    /// Current working directory reported via OSC 7 when the command started.
    pub cwd: Option<String>,
    /// Unix wall-clock milliseconds when the command started (`133;C`).
    pub started_at_ms: u64,
    /// Unix wall-clock milliseconds when the command finished (`133;D`/`A`).
    pub ended_at_ms: Option<u64>,
    /// `ended_at_ms - started_at_ms`, clamped at 0.
    pub duration_ms: Option<u64>,
    /// Exit code from `133;D;<code>`, when the shell reported one.
    pub exit_code: Option<i32>,
    /// True between `133;C` and `133;D` (or the next prompt).
    pub running: bool,
    /// Block output ring byte watermark when the command started.
    pub start_seq: u64,
    /// Block output ring byte watermark when the command finished.
    pub end_seq: Option<u64>,
    /// Provenance of the record (always `"osc133"`).
    pub source: String,
    /// Always `true`: terminal output is not authenticated.
    pub untrusted: bool,
    /// Trust classification (always `"untrusted_terminal_output"`).
    pub trust: String,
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
    /// Structured command records, oldest to newest, bounded to
    /// [`COMMAND_RECORD_RING_CAPACITY`]. Skipped when empty so responses for
    /// blocks without OSC 133 commands stay byte-identical to before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<CommandRecord>,
}

/// Context stamped onto command records by [`Osc133CommandTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandHistoryContext<'a> {
    /// Unix wall-clock milliseconds at which the bytes/event were observed.
    pub now_ms: u64,
    /// Block output ring byte watermark for this observation.
    pub seq: u64,
    /// Working directory from OSC 7, when known.
    pub cwd: Option<&'a str>,
}

/// Semantic transition emitted by [`Osc133CommandTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandTransition {
    PromptReady,
    CommandStarted { index: u64, command: String },
    CommandFinished { record: CommandRecord },
}

/// Pure OSC 133 command history state machine for one terminal block.
///
/// Feed it either raw bytes via [`feed`](Self::feed) (which runs the shared
/// [`Osc133Parser`]) or the canonical [`SemanticPromptEvent`]s emitted by the
/// VT engine via [`apply_prompt`](Self::apply_prompt). It maintains the legacy
/// `last_*`/`running_command`/`history` projection unchanged and adds a
/// bounded ring of [`CommandRecord`]s with trust/provenance metadata.
#[derive(Debug, Default)]
pub struct Osc133CommandTracker {
    parser: Osc133Parser,
    last_command: Option<String>,
    last_exit_code: Option<i32>,
    last_prompt_at: Option<u64>,
    running_command: Option<String>,
    running_started_at_secs: Option<u64>,
    running_record: Option<CommandRecord>,
    next_index: u64,
    history: VecDeque<CommandHistoryEntry>,
    commands: VecDeque<CommandRecord>,
}

impl Osc133CommandTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Parse `bytes` with the shared OSC 133 parser and apply every event.
    pub fn feed(
        &mut self,
        bytes: &[u8],
        ctx: &CommandHistoryContext<'_>,
    ) -> Vec<CommandTransition> {
        let events = self.parser.feed(bytes);
        let mut out = Vec::new();
        for event in &events {
            out.extend(self.apply_prompt(event, ctx));
        }
        out
    }

    /// Apply one canonical semantic prompt event.
    pub fn apply_prompt(
        &mut self,
        event: &SemanticPromptEvent,
        ctx: &CommandHistoryContext<'_>,
    ) -> Vec<CommandTransition> {
        let mut out = Vec::new();
        let now_secs = ctx.now_ms / 1000;
        match event.kind {
            SemanticPromptKind::PromptStart => {
                // If a previous command never emitted `133;D`, finalize it cleanly.
                if let Some(record) = self.finish_running(None, ctx) {
                    self.last_command = Some(record.command.clone());
                    out.push(CommandTransition::CommandFinished { record });
                }
                self.last_prompt_at = Some(now_secs);
                out.push(CommandTransition::PromptReady);
            }
            SemanticPromptKind::InputStart => {
                let prompt_newly_ready = self.last_prompt_at.is_none();
                if prompt_newly_ready {
                    self.last_prompt_at = Some(now_secs);
                    out.push(CommandTransition::PromptReady);
                }
            }
            SemanticPromptKind::OutputStart => {
                if let Some(record) = self.finish_running(None, ctx) {
                    self.last_command = Some(record.command.clone());
                    out.push(CommandTransition::CommandFinished { record });
                }
                let command = event.command.trim();
                if command.is_empty() {
                    self.running_command = None;
                    self.running_started_at_secs = None;
                } else {
                    let index = self.next_index;
                    self.next_index = self.next_index.saturating_add(1);
                    let record = CommandRecord {
                        index,
                        command: command.to_string(),
                        cwd: ctx.cwd.filter(|cwd| !cwd.is_empty()).map(str::to_string),
                        started_at_ms: ctx.now_ms,
                        ended_at_ms: None,
                        duration_ms: None,
                        exit_code: None,
                        running: true,
                        start_seq: ctx.seq,
                        end_seq: None,
                        source: COMMAND_SOURCE_OSC133.to_string(),
                        untrusted: true,
                        trust: COMMAND_TRUST_UNTRUSTED_TERMINAL_OUTPUT.to_string(),
                    };
                    self.running_command = Some(record.command.clone());
                    self.running_started_at_secs = Some(now_secs);
                    self.push_command_record(record.clone());
                    self.running_record = Some(record.clone());
                    out.push(CommandTransition::CommandStarted {
                        index,
                        command: record.command,
                    });
                }
            }
            SemanticPromptKind::CommandEnd => {
                let exit_code = event.has_exit_code.then_some(event.exit_code);
                if let Some(code) = exit_code {
                    self.last_exit_code = Some(code);
                }
                if let Some(record) = self.finish_running(exit_code, ctx) {
                    self.last_command = Some(record.command.clone());
                    out.push(CommandTransition::CommandFinished { record });
                }
            }
        }
        out
    }

    fn finish_running(
        &mut self,
        exit_code: Option<i32>,
        ctx: &CommandHistoryContext<'_>,
    ) -> Option<CommandRecord> {
        let mut record = self.running_record.take()?;
        let started_at_secs = self.running_started_at_secs.take();
        self.running_command = None;
        let now_secs = ctx.now_ms / 1000;
        record.ended_at_ms = Some(ctx.now_ms);
        record.duration_ms = Some(ctx.now_ms.saturating_sub(record.started_at_ms));
        record.exit_code = exit_code;
        record.running = false;
        record.end_seq = Some(ctx.seq);
        if let Some(slot) = self
            .commands
            .iter_mut()
            .rev()
            .find(|candidate| candidate.index == record.index)
        {
            *slot = record.clone();
        }
        self.push_history(CommandHistoryEntry {
            command: record.command.clone(),
            exit_code,
            started_at: started_at_secs.or(Some(record.started_at_ms / 1000)),
            finished_at: Some(now_secs),
        });
        Some(record)
    }

    fn push_history(&mut self, entry: CommandHistoryEntry) {
        while self.history.len() >= COMMAND_HISTORY_LEGACY_CAPACITY {
            self.history.pop_front();
        }
        self.history.push_back(entry);
    }

    fn push_command_record(&mut self, record: CommandRecord) {
        while self.commands.len() >= COMMAND_RECORD_RING_CAPACITY {
            self.commands.pop_front();
        }
        self.commands.push_back(record);
    }

    pub fn snapshot(&self) -> CommandHistorySnapshot {
        CommandHistorySnapshot {
            last_command: self.last_command.clone(),
            last_exit_code: self.last_exit_code,
            last_prompt_at: self.last_prompt_at,
            running_command: self.running_command.clone(),
            history: self.history.iter().cloned().collect(),
            commands: self.commands.iter().cloned().collect(),
        }
    }
}

/// OSC 9 / OSC 777 desktop notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopNotificationEvent {
    #[serde(default = "default_notification_source")]
    pub source: String,
    #[serde(default)]
    pub title: String,
    pub body: String,
}

fn default_notification_source() -> String {
    "osc9".into()
}

/// Current progress indicator state reported by OSC 9;4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressState {
    Remove,
    Set,
    Error,
    Indeterminate,
    Pause,
    #[serde(other)]
    Unknown,
}

/// OSC 9;4 progress report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressEvent {
    #[serde(default = "default_progress_state")]
    pub state: ProgressState,
    #[serde(default = "default_progress")]
    pub progress: i8,
}

fn default_progress_state() -> ProgressState {
    ProgressState::Remove
}

/// Metadata event produced while feeding bytes into a terminal block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalMetadataEvent {
    ProgramStatus(ProgramStatusEvent),
    SemanticPrompt(SemanticPromptEvent),
    Notification(DesktopNotificationEvent),
    Progress(ProgressEvent),
}

/// Unknown metadata event retained for forward-compatible clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnknownTerminalMetadataEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(flatten)]
    pub fields: serde_json::Map<String, serde_json::Value>,
}

/// Current program status projection derived from the OSC 7501 record stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusState {
    #[serde(default)]
    pub records: Vec<ProgramStatusRecord>,
    #[serde(default)]
    pub activity: String,
    #[serde(default)]
    pub focused_record_id: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub owners: std::collections::BTreeMap<String, ProcessOwner>,
}

impl Default for ProgramStatusState {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            activity: "idle".into(),
            focused_record_id: String::new(),
            owners: std::collections::BTreeMap::new(),
        }
    }
}

/// Rex sort order for OSC 7501 record IDs: root `""` first, then each parent
/// strictly before its `/`-delimited children, and lexicographically among siblings.
fn cmp_program_status_id(a: &str, b: &str) -> std::cmp::Ordering {
    if a == b {
        return std::cmp::Ordering::Equal;
    }
    if a.is_empty() {
        return std::cmp::Ordering::Less;
    }
    if b.is_empty() {
        return std::cmp::Ordering::Greater;
    }
    let mut sa = a.split('/');
    let mut sb = b.split('/');
    loop {
        match (sa.next(), sb.next()) {
            (Some(pa), Some(pb)) => {
                let ord = pa.cmp(pb);
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return std::cmp::Ordering::Equal,
        }
    }
}

impl ProgramStatusState {
    pub const MAX_RECORDS: usize = 64;

    pub fn apply(&mut self, event: &ProgramStatusEvent) {
        let _ = self.apply_with_owner(event, None);
    }

    pub fn apply_with_owner(
        &mut self,
        event: &ProgramStatusEvent,
        owner: Option<ProcessOwner>,
    ) -> ProgramStatusDelta {
        let record = event.record.clone();
        if record.state == "clear" {
            let mut removed = Vec::new();
            if record.id.is_empty() {
                removed.extend(self.records.drain(..).map(|r| r.id));
                self.owners.clear();
            } else {
                let prefix = format!("{}/", record.id);
                let mut kept = Vec::with_capacity(self.records.len());
                for existing in self.records.drain(..) {
                    if existing.id == record.id || existing.id.starts_with(&prefix) {
                        self.owners.remove(&existing.id);
                        removed.push(existing.id);
                    } else {
                        kept.push(existing);
                    }
                }
                self.records = kept;
            }
            self.recompute_activity();
            if removed.is_empty() {
                return ProgramStatusDelta::Unchanged;
            }
            return ProgramStatusDelta::Removed {
                ids: removed,
                reason: "clear",
            };
        }

        let id = record.id.clone();
        let mut evicted_ids = Vec::new();
        if let Some(existing) = self.records.iter_mut().find(|existing| existing.id == id) {
            *existing = record;
        } else {
            if self.records.len() >= Self::MAX_RECORDS {
                // Evict oldest record by updated_at (matching Rex 64-record cap)
                if let Some((evict_idx, _)) = self
                    .records
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, r)| (r.updated_at, r.seq))
                {
                    let ev = self.records.remove(evict_idx);
                    self.owners.remove(&ev.id);
                    evicted_ids.push(ev.id);
                }
            }
            self.records.push(record);
        }
        if let Some(own) = owner {
            self.owners.insert(id.clone(), own);
        } else {
            self.owners.remove(&id);
        }
        self.records.sort_by(|a, b| cmp_program_status_id(&a.id, &b.id));
        self.recompute_activity();

        let rex_rec = self
            .rex_record_for(&id)
            .expect("just-inserted record must exist");
        ProgramStatusDelta::Changed {
            id,
            record: rex_rec,
            evicted_ids,
        }
    }

    pub fn clear(&mut self) {
        let _ = self.clear_with_ids();
    }

    pub fn clear_with_ids(&mut self) -> Vec<String> {
        let removed: Vec<String> = self.records.drain(..).map(|r| r.id).collect();
        self.owners.clear();
        self.activity = "idle".into();
        self.focused_record_id.clear();
        removed
    }

    pub fn clear_working_on_prompt(&mut self) {
        let _ = self.clear_working_on_prompt_ids();
    }

    pub fn clear_working_on_prompt_ids(&mut self) -> Vec<String> {
        let mut removed = Vec::new();
        let mut kept = Vec::with_capacity(self.records.len());
        for rec in self.records.drain(..) {
            if rec.state == "working" || rec.state == "blocked" {
                self.owners.remove(&rec.id);
                removed.push(rec.id);
            } else {
                kept.push(rec);
            }
        }
        self.records = kept;
        self.recompute_activity();
        removed
    }

    /// Resolve `effective_app` by walking up `/`-separated ancestors to the root record.
    fn effective_app_for(&self, id: &str) -> String {
        if let Some(r) = self.records.iter().find(|r| r.id == id) {
            if !r.app.is_empty() {
                return r.app.clone();
            }
        }
        let mut cur = id;
        while let Some((parent, _)) = cur.rsplit_once('/') {
            if let Some(r) = self.records.iter().find(|r| r.id == parent) {
                if !r.app.is_empty() {
                    return r.app.clone();
                }
            }
            cur = parent;
        }
        if !id.is_empty() {
            if let Some(root) = self.records.iter().find(|r| r.id.is_empty()) {
                if !root.app.is_empty() {
                    return root.app.clone();
                }
            }
        }
        String::new()
    }

    pub fn rex_record_for(&self, id: &str) -> Option<RexProgramStatusRecord> {
        let r = self.records.iter().find(|r| r.id == id)?;
        let kind = if r.kind.is_empty() || r.kind == "none" {
            None
        } else {
            Some(r.kind.clone())
        };
        let progress = if r.progress >= 0 && (r.state == "working" || r.state == "blocked") {
            Some(r.progress as u8)
        } else {
            None
        };
        Some(RexProgramStatusRecord {
            id: r.id.clone(),
            state: r.state.clone(),
            kind,
            progress,
            app: r.app.clone(),
            effective_app: self.effective_app_for(&r.id),
            title: r.title.clone(),
            msg: r.message.clone(),
            updated_at: format_rfc3339_utc(r.updated_at),
            owner: self.owners.get(&r.id).cloned(),
        })
    }

    /// Return all records in Rex hierarchical sort order (`""` first, parent before children).
    pub fn rex_records(&self) -> Vec<RexProgramStatusRecord> {
        let mut ids: Vec<&str> = self.records.iter().map(|r| r.id.as_str()).collect();
        ids.sort_by(|a, b| cmp_program_status_id(a, b));
        ids.into_iter()
            .filter_map(|id| self.rex_record_for(id))
            .collect()
    }

    fn recompute_activity(&mut self) {
        const PRIORITY: &[&str] = &["error", "blocked", "working", "done", "idle"];
        self.activity = PRIORITY
            .iter()
            .find_map(|state| {
                self.records
                    .iter()
                    .any(|record| record.state == *state)
                    .then(|| (*state).to_string())
            })
            .unwrap_or_else(|| "idle".into());
    }
}

/// `TERM_EVENT` payload. Existing lifecycle events remain JSON objects with
/// their historical fields; metadata events flatten the event payload beside
/// `type` so clients can decode them directly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEventPayload {
    Metadata {
        event: TerminalMetadataEvent,
        block_id: String,
        at: u64,
        seq: u64,
    },
    UnknownMetadata {
        event: UnknownTerminalMetadataEvent,
        block_id: String,
        at: u64,
        seq: u64,
    },
    Other(serde_json::Value),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum TermEventPayloadRepr {
    Metadata {
        #[serde(flatten)]
        event: TerminalMetadataEvent,
        #[serde(default)]
        block_id: String,
        #[serde(default)]
        at: u64,
        #[serde(default)]
        seq: u64,
    },
    UnknownMetadata {
        #[serde(flatten)]
        event: UnknownTerminalMetadataEvent,
        #[serde(default)]
        block_id: String,
        #[serde(default)]
        at: u64,
        #[serde(default)]
        seq: u64,
    },
    Other(serde_json::Value),
}

impl From<TermEventPayloadRepr> for TermEventPayload {
    fn from(value: TermEventPayloadRepr) -> Self {
        match value {
            TermEventPayloadRepr::Metadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayload::Metadata {
                event,
                block_id,
                at,
                seq,
            },
            TermEventPayloadRepr::UnknownMetadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayload::UnknownMetadata {
                event,
                block_id,
                at,
                seq,
            },
            TermEventPayloadRepr::Other(value) => TermEventPayload::Other(value),
        }
    }
}

impl Serialize for TermEventPayload {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let repr = match self {
            TermEventPayload::Metadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayloadRepr::Metadata {
                event: event.clone(),
                block_id: block_id.clone(),
                at: *at,
                seq: *seq,
            },
            TermEventPayload::UnknownMetadata {
                event,
                block_id,
                at,
                seq,
            } => TermEventPayloadRepr::UnknownMetadata {
                event: event.clone(),
                block_id: block_id.clone(),
                at: *at,
                seq: *seq,
            },
            TermEventPayload::Other(value) => TermEventPayloadRepr::Other(value.clone()),
        };
        repr.serialize(serializer)
    }
}

/// Route a `TERM_EVENT` JSON payload to typed metadata or the generic fallback.
pub fn decode_term_event_payload(raw: &[u8]) -> Result<TermEventPayload, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_slice(raw)?;
    let event_type = value.get("type").and_then(|v| v.as_str());
    let is_lifecycle = matches!(
        event_type,
        Some(
            "child_exited"
                | "session_dormant"
                | "session_woken"
                | "seq_gap"
                | "title"
                | "resize"
                | "theme"
        )
    );
    if is_lifecycle || event_type.is_none() {
        return Ok(TermEventPayload::Other(value));
    }
    match serde_json::from_value::<TermEventPayloadRepr>(value.clone()) {
        Ok(payload) => Ok(payload.into()),
        Err(_) => Ok(TermEventPayload::Other(value)),
    }
}

impl<'de> Deserialize<'de> for TermEventPayload {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let bytes = serde_json::to_vec(&value).map_err(serde::de::Error::custom)?;
        decode_term_event_payload(&bytes).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_events_use_flat_term_event_schema() {
        let payload = TermEventPayload::Metadata {
            event: TerminalMetadataEvent::ProgramStatus(ProgramStatusEvent {
                record: ProgramStatusRecord {
                    id: "build/test".into(),
                    state: "working".into(),
                    kind: "none".into(),
                    progress: 42,
                    app: "cargo".into(),
                    title: "tests".into(),
                    message: "running".into(),
                    updated_at: 1797612000,
                    seq: 11,
                },
            }),
            block_id: "block-1".into(),
            at: 1797612000,
            seq: 11,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["type"], "program_status");
        assert_eq!(value["block_id"], "block-1");
        assert_eq!(value["record"]["progress"], 42);
        assert_eq!(value["at"], 1797612000);
        assert_eq!(value["seq"], 11);
        assert_eq!(value["record"]["seq"], 11);

        let decoded = decode_term_event_payload(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn lifecycle_events_decode_as_other_and_do_not_copy_at_into_seq() {
        let gap = decode_term_event_payload(
            br#"{"type":"seq_gap","seq":42,"reason":"since_seq_unavailable"}"#,
        )
        .unwrap();
        assert!(matches!(gap, TermEventPayload::Other(ref v) if v["type"] == "seq_gap"));

        let exited = decode_term_event_payload(br#"{"type":"child_exited","exit_code":0}"#).unwrap();
        assert!(matches!(exited, TermEventPayload::Other(ref v) if v["type"] == "child_exited"));

        // An unknown future metadata type still decodes as UnknownMetadata, and
        // `at` (Unix seconds) is kept separate from `seq` (byte watermark).
        let future = decode_term_event_payload(
            br#"{"type":"future_meta","block_id":"block-1","at":1797612000}"#,
        )
        .unwrap();
        assert!(matches!(
            future,
            TermEventPayload::UnknownMetadata { at: 1797612000, seq: 0, .. }
        ));
        // Non-object or non-string `type` valid JSON must fall back to Other instead of erroring.
        let non_str = decode_term_event_payload(br#"{"type":123}"#).unwrap();
        assert!(matches!(non_str, TermEventPayload::Other(_)));
        let arr = decode_term_event_payload(br#"[1,2,3]"#).unwrap();
        assert!(matches!(arr, TermEventPayload::Other(_)));
    }

    #[test]
    fn progress_defaults_to_omitted_percentage() {
        let payload = TermEventPayload::Metadata {
            event: TerminalMetadataEvent::Progress(ProgressEvent {
                state: ProgressState::Indeterminate,
                progress: -1,
            }),
            block_id: String::new(),
            at: 0,
            seq: 0,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(value["state"], "indeterminate");
        assert_eq!(value["progress"], -1);

        let decoded = decode_term_event_payload(
            br#"{"type":"progress","state":"future_state","progress":-1,"seq":0}"#,
        )
        .unwrap();
        assert!(matches!(
            decoded,
            TermEventPayload::Metadata {
                event: TerminalMetadataEvent::Progress(ProgressEvent {
                    state: ProgressState::Unknown,
                    progress: -1
                }),
                ..
            }
        ));
    }

    #[test]
    fn program_status_projection_applies_clear_and_priority() {
        let mut state = ProgramStatusState::default();
        state.apply(&ProgramStatusEvent {
            record: ProgramStatusRecord {
                id: "root".into(),
                state: "working".into(),
                kind: "none".into(),
                progress: -1,
                app: "cargo".into(),
                title: String::new(),
                message: String::new(),
                updated_at: 1,
                seq: 0,
            },
        });
        state.apply(&ProgramStatusEvent {
            record: ProgramStatusRecord {
                id: "root/child".into(),
                state: "blocked".into(),
                kind: "question".into(),
                progress: -1,
                app: String::new(),
                title: String::new(),
                message: String::new(),
                updated_at: 2,
                seq: 0,
            },
        });
        assert_eq!(state.activity, "blocked");
        state.apply(&ProgramStatusEvent {
            record: ProgramStatusRecord {
                id: "root".into(),
                state: "clear".into(),
                kind: "none".into(),
                progress: -1,
                app: String::new(),
                title: String::new(),
                message: String::new(),
                updated_at: 3,
                seq: 0,
            },
        });
        assert!(state.records.is_empty());
        assert_eq!(state.activity, "idle");
    }

    fn osc133_events(input: &str, chunks: &[usize]) -> Vec<SemanticPromptEvent> {
        let mut parser = Osc133Parser::new();
        let bytes = input.as_bytes();
        let mut out = Vec::new();
        let mut rest = bytes;
        for &n in chunks {
            let take = n.min(rest.len());
            out.extend(parser.feed(&rest[..take]));
            rest = &rest[take..];
        }
        out.extend(parser.feed(rest));
        out
    }

    #[test]
    fn parse_osc133_payload_handles_markers_params_and_edge_cases() {
        let a = parse_osc133_payload("133;A;k=r").unwrap();
        assert_eq!(a.kind, SemanticPromptKind::PromptStart);
        assert_eq!(a.prompt_kind, SemanticPromptPromptKind::Right);
        assert_eq!(
            parse_osc133_payload("133;A;k=s").unwrap().prompt_kind,
            SemanticPromptPromptKind::Secondary
        );
        assert_eq!(
            parse_osc133_payload("133;A;k=c").unwrap().prompt_kind,
            SemanticPromptPromptKind::Continuation
        );
        assert_eq!(
            parse_osc133_payload("133;A;k=unknown").unwrap().prompt_kind,
            SemanticPromptPromptKind::Primary
        );
        // D without a code: no exit code reported.
        let d = parse_osc133_payload("133;D").unwrap();
        assert_eq!(d.kind, SemanticPromptKind::CommandEnd);
        assert!(!d.has_exit_code);
        assert_eq!(d.exit_code, 0);
        let d_empty = parse_osc133_payload("133;D;").unwrap();
        assert!(!d_empty.has_exit_code);
        // Negative and out-of-range exit codes.
        let d_neg = parse_osc133_payload("133;D;-1").unwrap();
        assert!(d_neg.has_exit_code && d_neg.exit_code == -1);
        assert!(!parse_osc133_payload("133;D;999999999999999999999")
            .unwrap()
            .has_exit_code);
        // err= and exit code together.
        let d_err = parse_osc133_payload("133;D;1;err=boom").unwrap();
        assert!(d_err.has_exit_code && d_err.exit_code == 1);
        assert_eq!(d_err.error, "boom");
        // cmdline parameters on C.
        let c = parse_osc133_payload("133;C;cmdline=ls%20-la").unwrap();
        assert_eq!(c.kind, SemanticPromptKind::OutputStart);
        assert_eq!(c.command, "ls%20-la");
        let c_url = parse_osc133_payload("133;C;cmdline_url=file:///x").unwrap();
        assert_eq!(c_url.command, "file:///x");
        // Unknown markers and non-133 payloads are ignored.
        assert!(parse_osc133_payload("133;X").is_none());
        assert!(parse_osc133_payload("7;file:///tmp").is_none());
        assert!(parse_osc133_payload("133;").is_none());
    }

    #[test]
    fn osc133_parser_captures_input_strips_ansi_and_handles_d_without_code() {
        let events = osc133_events(
            "\x1b]133;A\x07$ \x1b]133;B\x07falsx\x7fe \x1b[32mhi\x1b[0m\r\n\x1b]133;C\x07out\x1b]133;D\x07",
            &[7, 3],
        );
        let kinds: Vec<_> = events.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            [
                SemanticPromptKind::PromptStart,
                SemanticPromptKind::InputStart,
                SemanticPromptKind::OutputStart,
                SemanticPromptKind::CommandEnd
            ]
        );
        // Backspace removed `x`, CSI was skipped, CR/LF folded to a space.
        assert_eq!(events[2].command, "false hi");
        assert!(!events[3].has_exit_code);
        assert_eq!(events[3].exit_code, 0);
    }

    #[test]
    fn osc133_parser_ignores_shell_prompts_without_markers_and_parses_in_alt_screen() {
        let mut parser = Osc133Parser::new();
        assert!(parser.feed(b"$ echo hello\r\nhello\r\n$ ").is_empty());
        // OSC 7 alongside OSC 133 is ignored without breaking the marker stream.
        let events = parser.feed(b"\x1b]7;file://host/tmp\x07\x1b]133;A\x1b\\\x1b]133;B\x07ls\x1b]133;C\x1b\\\x1b]133;D;2\x1b\\");
        assert_eq!(events.len(), 4);
        assert_eq!(events[2].command, "ls");
        assert!(events[3].has_exit_code && events[3].exit_code == 2);
        // Alt-screen switches do not suppress OSC 133 parsing.
        let mut parser = Osc133Parser::new();
        let events = parser.feed(b"\x1b[?1049h\x1b]133;A\x07prompt\x1b]133;D;0\x07\x1b[?1049l");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, SemanticPromptKind::PromptStart);
        assert_eq!(events[1].kind, SemanticPromptKind::CommandEnd);
    }

    #[test]
    fn osc133_parser_handles_multiple_commands_and_chunk_boundaries() {
        let input = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07one\x1b]133;C\x07o\x1b]133;D;0\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07two\x1b]133;C\x07oo\x1b]133;D;3\x07"
        );
        let events = osc133_events(input, &[1, 2, 5, 9, 17, 4, 23]);
        assert_eq!(events.len(), 8);
        let c_events: Vec<_> = events
            .iter()
            .filter(|e| e.kind == SemanticPromptKind::OutputStart)
            .collect();
        assert_eq!(c_events.len(), 2);
        assert_eq!(c_events[0].command, "one");
        assert_eq!(c_events[1].command, "two");
        let d_events: Vec<_> = events
            .iter()
            .filter(|e| e.kind == SemanticPromptKind::CommandEnd)
            .collect();
        assert_eq!(d_events[0].exit_code, 0);
        assert_eq!(d_events[1].exit_code, 3);
    }

    fn ctx_at(now_ms: u64, seq: u64, cwd: Option<&str>) -> CommandHistoryContext<'_> {
        CommandHistoryContext { now_ms, seq, cwd }
    }

    #[test]
    fn tracker_records_running_and_completed_command_records_with_provenance() {
        let mut tracker = Osc133CommandTracker::new();
        let events = osc133_events(
            "\x1b]133;A\x07$ \x1b]133;B\x07echo hi\x1b]133;C\x07",
            &[],
        );
        let mut transitions = Vec::new();
        for ev in &events {
            transitions.extend(tracker.apply_prompt(ev, &ctx_at(1_000, 10, Some("/work"))));
        }
        assert!(matches!(transitions[0], CommandTransition::PromptReady));
        assert!(matches!(
            &transitions[1],
            CommandTransition::CommandStarted { index: 0, command } if command == "echo hi"
        ));
        let mid = tracker.snapshot();
        assert_eq!(mid.running_command.as_deref(), Some("echo hi"));
        assert!(mid.history.is_empty());
        assert_eq!(mid.commands.len(), 1);
        let running = &mid.commands[0];
        assert_eq!(running.index, 0);
        assert_eq!(running.command, "echo hi");
        assert_eq!(running.cwd.as_deref(), Some("/work"));
        assert_eq!(running.started_at_ms, 1_000);
        assert_eq!(running.ended_at_ms, None);
        assert_eq!(running.duration_ms, None);
        assert_eq!(running.running, true);
        assert_eq!(running.start_seq, 10);
        assert_eq!(running.end_seq, None);
        assert_eq!(running.source, COMMAND_SOURCE_OSC133);
        assert!(running.untrusted);
        assert_eq!(running.trust, COMMAND_TRUST_UNTRUSTED_TERMINAL_OUTPUT);

        let done = tracker.apply_prompt(
            &parse_osc133_payload("133;D;0").unwrap(),
            &ctx_at(1_250, 20, Some("/work")),
        );
        assert!(matches!(
            &done[0],
            CommandTransition::CommandFinished { record }
                if record.index == 0
                    && record.running == false
                    && record.exit_code == Some(0)
                    && record.ended_at_ms == Some(1_250)
                    && record.duration_ms == Some(250)
                    && record.end_seq == Some(20)
        ));
        let after = tracker.snapshot();
        assert_eq!(after.running_command, None);
        assert_eq!(after.last_command.as_deref(), Some("echo hi"));
        assert_eq!(after.last_exit_code, Some(0));
        assert_eq!(after.history.len(), 1);
        assert_eq!(after.history[0].command, "echo hi");
        assert_eq!(after.commands.len(), 1);
        assert!(!after.commands[0].running);
        assert_eq!(after.commands[0].exit_code, Some(0));
        // `duration_ms` is a u64 saturating subtraction, so it is never negative.
        assert_eq!(after.commands[0].duration_ms, Some(250));
    }

    #[test]
    fn tracker_handles_d_without_code_and_d_without_command() {
        let mut tracker = Osc133CommandTracker::new();
        let events = osc133_events(
            "\x1b]133;A\x07$ \x1b]133;B\x07ls\x1b]133;C\x07\x1b]133;D\x07",
            &[],
        );
        for ev in &events {
            tracker.apply_prompt(ev, &ctx_at(2_000, 5, None));
        }
        let snap = tracker.snapshot();
        assert_eq!(snap.commands.len(), 1);
        assert_eq!(snap.commands[0].exit_code, None);
        assert_eq!(snap.commands[0].ended_at_ms, Some(2_000));
        assert_eq!(snap.commands[0].duration_ms, Some(0));
        assert_eq!(snap.last_exit_code, None);
        assert_eq!(snap.last_command.as_deref(), Some("ls"));

        // D with no running command only updates `last_exit_code`.
        let t = tracker.apply_prompt(
            &parse_osc133_payload("133;D;9").unwrap(),
            &ctx_at(2_500, 6, None),
        );
        assert!(t.is_empty());
        let snap = tracker.snapshot();
        assert_eq!(snap.last_exit_code, Some(9));
        assert_eq!(snap.commands.len(), 1);
        assert_eq!(snap.history.len(), 1);
    }

    #[test]
    fn tracker_finalizes_unfinished_command_on_next_prompt_and_handles_multiple_commands() {
        let mut tracker = Osc133CommandTracker::new();
        let events = osc133_events(
            concat!(
                "\x1b]133;A\x07$ \x1b]133;B\x07first\x1b]133;C\x07out",
                // No `133;D`; the next prompt finalizes it with exit_code = None.
                "\x1b]133;A\x07$ \x1b]133;B\x07second\x1b]133;C\x07\x1b]133;D;7\x07"
            ),
            &[],
        );
        let mut transitions = Vec::new();
        for ev in &events {
            transitions.extend(tracker.apply_prompt(ev, &ctx_at(3_000, 1, None)));
        }
        let snap = tracker.snapshot();
        assert_eq!(snap.commands.len(), 2);
        assert_eq!(snap.commands[0].command, "first");
        assert_eq!(snap.commands[0].exit_code, None);
        assert!(!snap.commands[0].running);
        assert_eq!(snap.commands[1].command, "second");
        assert_eq!(snap.commands[1].exit_code, Some(7));
        assert_eq!(snap.commands[1].index, 1);
        assert!(matches!(
            transitions.last().unwrap(),
            CommandTransition::CommandFinished { record } if record.index == 1
        ));
        assert_eq!(snap.history.len(), 2);
    }

    #[test]
    fn tracker_command_ring_is_bounded_and_chronological() {
        assert_eq!(COMMAND_RECORD_RING_CAPACITY, 200);
        let mut tracker = Osc133CommandTracker::new();
        let total = 230u64;
        for i in 0..total {
            let cmd = format!("cmd-{i}");
            let input = format!(
                "\x1b]133;A\x07$ \x1b]133;B\x07{cmd}\x1b]133;C\x07\x1b]133;D;{i}\x07"
            );
            for ev in osc133_events(&input, &[]) {
                tracker.apply_prompt(&ev, &ctx_at(10_000 + i * 10, i, Some("/tmp")));
            }
        }
        let snap = tracker.snapshot();
        assert_eq!(snap.commands.len(), COMMAND_RECORD_RING_CAPACITY);
        // Oldest -> newest, keeping the newest 200 records.
        assert_eq!(snap.commands[0].index, total - 200);
        assert_eq!(snap.commands[0].command, "cmd-30");
        for pair in snap.commands.windows(2) {
            assert!(pair[0].index < pair[1].index);
            assert!(pair[1].index == pair[0].index + 1);
        }
        assert_eq!(snap.commands.last().unwrap().index, total - 1);
        assert_eq!(snap.commands.last().unwrap().command, "cmd-229");
        // Legacy `history` stays capped at 64.
        assert_eq!(snap.history.len(), COMMAND_HISTORY_LEGACY_CAPACITY);
        assert_eq!(snap.history.last().unwrap().command, "cmd-229");
    }

    #[test]
    fn tracker_clock_skew_never_yields_negative_duration() {
        let mut tracker = Osc133CommandTracker::new();
        let mut transitions = Vec::new();
        transitions.extend(tracker.apply_prompt(
            &parse_osc133_payload("133;C;cmdline=x").unwrap(),
            &ctx_at(5_000, 1, None),
        ));
        // Second observation has an earlier wall clock (NTP step backwards).
        let done = tracker.apply_prompt(
            &parse_osc133_payload("133;D;0").unwrap(),
            &ctx_at(4_000, 2, None),
        );
        assert!(matches!(
            &done[0],
            CommandTransition::CommandFinished { record } if record.duration_ms == Some(0)
        ));
        let _ = transitions;
    }

    // Real bash 5.1 readline echo for a bracketed paste (`\x1b[200~...\x1b[201~`
    // followed by a separate Enter): the paste is highlighted and echoed once,
    // then on Enter readline returns to column 0, skips the prompt width with
    // `CSI C`, and re-emits the full line before `\r\n`.
    const BASH_SINGLE_PASTE_ECHO: &str = concat!(
        "\x1b]133;A\x07$ \x1b]133;B\x07",
        "\x1b[7mecho hello-world\x1b[27m",
        "\r\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C",
        "echo hello-world\r\n\x1b[?2004l\r",
        "\x1b]133;C\x07",
    );

    #[test]
    fn osc133_parser_bracketed_paste_echo_records_single_command_once() {
        let events = osc133_events(BASH_SINGLE_PASTE_ECHO, &[]);
        let c_events: Vec<_> = events
            .iter()
            .filter(|e| e.kind == SemanticPromptKind::OutputStart)
            .collect();
        assert_eq!(c_events.len(), 1);
        assert_eq!(c_events[0].command, "echo hello-world");
        assert!(!c_events[0]
            .command
            .contains("echo hello-world echo hello-world"));

        let mut tracker = Osc133CommandTracker::new();
        tracker.feed(BASH_SINGLE_PASTE_ECHO.as_bytes(), &ctx_at(1_000, 1, None));
        tracker.feed(b"\x1b]133;D;0\x07", &ctx_at(1_100, 2, None));
        let snap = tracker.snapshot();
        assert_eq!(snap.last_command.as_deref(), Some("echo hello-world"));
        assert_eq!(snap.commands.len(), 1);
        assert_eq!(snap.commands[0].command, "echo hello-world");
        assert_eq!(snap.history.len(), 1);
        assert_eq!(snap.history[0].command, "echo hello-world");

        // Same stream delivered in adversarial chunk boundaries.
        for chunks in [
            vec![1usize; BASH_SINGLE_PASTE_ECHO.len()],
            vec![3, 1, 7, 11, 5, 13, 2, 17],
        ] {
            let events = osc133_events(BASH_SINGLE_PASTE_ECHO, &chunks);
            let cmd = &events
                .iter()
                .find(|e| e.kind == SemanticPromptKind::OutputStart)
                .unwrap()
                .command;
            assert_eq!(cmd, "echo hello-world");
        }
    }

    #[test]
    fn osc133_parser_normal_typing_is_unchanged() {
        let events = osc133_events(
            "\x1b]133;A\x07$ \x1b]133;B\x07echo typed\r\n\x1b[?2004l\r\x1b]133;C\x07",
            &[],
        );
        assert_eq!(events[2].kind, SemanticPromptKind::OutputStart);
        assert_eq!(events[2].command, "echo typed");
    }

    #[test]
    fn osc133_parser_records_two_distinct_pasted_commands_in_sequence() {
        let stream = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[7mecho hello-world\x1b[27m",
            "\r\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C",
            "echo hello-world\r\n\x1b[?2004l\r\x1b]133;C\x07\x1b]133;D;0\x07",
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[7mls -la /tmp\x1b[27m",
            "\r\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C",
            "ls -la /tmp\r\n\x1b[?2004l\r\x1b]133;C\x07\x1b]133;D;0\x07",
        );
        let mut tracker = Osc133CommandTracker::new();
        tracker.feed(stream.as_bytes(), &ctx_at(2_000, 1, None));
        let snap = tracker.snapshot();
        let cmds: Vec<_> = snap.commands.iter().map(|r| r.command.as_str()).collect();
        assert_eq!(cmds, ["echo hello-world", "ls -la /tmp"]);
        assert_eq!(snap.last_command.as_deref(), Some("ls -la /tmp"));
        assert_eq!(snap.history.len(), 2);
    }

    #[test]
    fn osc133_parser_preserves_multiline_bracketed_paste_and_redraw() {
        let multi = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[7mecho line1\x1b[27m\r\n\r\x1b[7mecho line2\x1b[27m",
            "\x1b[A\x08\x08echo line1\r\n\recho line2\r\n\x1b[?2004l\r",
            "\x1b]133;C\x07",
        );
        let events = osc133_events(multi, &[]);
        assert_eq!(events[2].command, "echo line1 echo line2");

        // Prompt-replaying readline variant (short continuation lines): readline
        // prints `\r` + PS1 + `133;B` before replaying the multi-line buffer.
        let multi_prompt = concat!(
            "\x1b]133;A\x07PROMPT$ \x1b]133;B\x07",
            "\x1b[7mecho a\x1b[27m\r\n\r\x1b[7mb\x1b[27m",
            "\x1b[A\rPROMPT$ \x1b]133;B\x07echo a\r\n\rb\r\n\x1b[?2004l\r",
            "\x1b]133;C\x07",
        );
        let events = osc133_events(multi_prompt, &[]);
        let c = events
            .iter()
            .rev()
            .find(|e| e.kind == SemanticPromptKind::OutputStart)
            .unwrap();
        assert_eq!(c.command, "echo a b");

        // Commands with spaces/flags are preserved byte-for-byte.
        let flags = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[7mcargo test -p kore-proto -- --nocapture\x1b[27m",
            "\rcargo test -p kore-proto -- --nocapture\r\n\x1b[?2004l\r",
            "\x1b]133;C\x07",
        );
        let events = osc133_events(flags, &[]);
        assert_eq!(events[2].command, "cargo test -p kore-proto -- --nocapture");
    }

    #[test]
    fn osc133_parser_handles_paste_edit_redraw_sequences() {
        // Paste then backspace: readline emits CR, prompt-width CUF, DCH (1P),
        // then re-emits the edited line.
        let edit = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[7mecho hellox\x1b[27m\r",
            "\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[1Pecho hello",
            "\r\n\x1b[?2004l\r\x1b]133;C\x07",
        );
        let events = osc133_events(edit, &[]);
        assert_eq!(
            events
                .iter()
                .find(|e| e.kind == SemanticPromptKind::OutputStart)
                .unwrap()
                .command,
            "echo hello"
        );

        // Paste then type: readline erases the highlighted paste with backspaces
        // and re-emits the whole line with the appended suffix.
        let append = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[7mecho hi\x1b[27m\x08\x08\x08\x08\x08\x08\x08echo hi there",
            "\r\n\x1b[?2004l\r\x1b]133;C\x07",
        );
        let events = osc133_events(append, &[]);
        assert_eq!(
            events
                .iter()
                .find(|e| e.kind == SemanticPromptKind::OutputStart)
                .unwrap()
                .command,
            "echo hi there"
        );

        // Redraw that clears the current line with EL (CSI K) before re-emitting,
        // plus literal bracketed-paste markers (zero-width CSI 200~/201~).
        let clear = concat!(
            "\x1b]133;A\x07$ \x1b]133;B\x07",
            "\x1b[200~\x1b[7mecho old\x1b[27m\x1b[201~",
            "\r\x1b[Kecho new\r\n\x1b]133;C\x07",
        );
        let events = osc133_events(clear, &[]);
        assert_eq!(
            events
                .iter()
                .find(|e| e.kind == SemanticPromptKind::OutputStart)
                .unwrap()
                .command,
            "echo new"
        );
    }
}
