//! Fast pure-Rust VT100/xterm emulator built on `vte` (zero GIL, sub-ms viewport snapshot).

use kore_proto::model::{mode_bits, CursorState, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use vte::{Params, Parser, Perform};

use crate::grid::GridState;
use crate::serialize::{build_scrollback_slice, build_viewport_snapshot, render_text_tail};
use crate::VtEngine;

impl Perform for GridState {
    fn print(&mut self, c: char) {
        self.put_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x08 => {
                self.pending_wrap = false;
                if self.cx > 0 {
                    self.cx -= 1;
                }
            }
            0x09 => {
                self.pending_wrap = false;
                let next = ((self.cx / 8) + 1) * 8;
                self.cx = next.min(self.cols.saturating_sub(1));
            }
            0x0a..=0x0c => self.linefeed(),
            0x0d => {
                self.pending_wrap = false;
                self.cx = 0;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        if !intermediates.is_empty() {
            return;
        }
        match byte {
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.linefeed(),
            b'E' => {
                self.cx = 0;
                self.linefeed();
            }
            b'M' => self.reverse_index(),
            b'c' => {
                let sz = self.size;
                let max_sb = self.max_scrollback;
                *self = GridState::new(sz, max_sb);
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let p = |idx: usize, def: usize| -> usize {
            params
                .iter()
                .nth(idx)
                .and_then(|s| s.first().copied())
                .map(|v| if v == 0 { def } else { v as usize })
                .unwrap_or(def)
        };
        let p0 = |idx: usize| -> usize {
            params
                .iter()
                .nth(idx)
                .and_then(|s| s.first().copied())
                .unwrap_or(0) as usize
        };

        if intermediates == b"?" {
            if matches!(action, 'h' | 'l') {
                let en = action == 'h';
                for item in params.iter() {
                    if let Some(&m) = item.first() {
                        self.set_dec_mode(m, en);
                    }
                }
            }
            return;
        }
        if intermediates == b">" {
            if action == 'c' && self.replies.len() < 16 {
                // Secondary DA (CSI > c)
                self.replies.push(b"\x1b[>0;276;0c".to_vec());
            }
            return;
        }
        if !intermediates.is_empty() {
            // Ignore CSI > 4;2 m (modifyOtherKeys), CSI # P (XTPUSHCOLORS), etc. so SGR/grid are never corrupted!
            return;
        }

        match action {
            'A' => {
                self.pending_wrap = false;
                let min_y = if self.cy >= self.scroll_top { self.scroll_top } else { 0 };
                self.cy = self.cy.saturating_sub(p(0, 1)).max(min_y);
            }
            'B' | 'e' => {
                self.pending_wrap = false;
                let max_y = if self.cy <= self.scroll_bottom {
                    self.scroll_bottom
                } else {
                    self.rows.saturating_sub(1)
                };
                self.cy = (self.cy + p(0, 1)).min(max_y);
            }
            'b' => {
                // CSI Ps b (REP: repeat preceding graphic character)
                if let Some(ch) = self.last_char {
                    let count = p(0, 1).min(self.cols.saturating_mul(4));
                    for _ in 0..count {
                        self.put_char(ch);
                    }
                }
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'C' | 'a' => {
                self.pending_wrap = false;
                self.cx = (self.cx + p(0, 1)).min(self.cols.saturating_sub(1));
            }
            'D' => {
                self.pending_wrap = false;
                self.cx = self.cx.saturating_sub(p(0, 1));
            }
            'E' => {
                self.pending_wrap = false;
                self.cx = 0;
                self.cy = (self.cy + p(0, 1)).min(self.rows.saturating_sub(1));
            }
            'F' => {
                self.pending_wrap = false;
                self.cx = 0;
                self.cy = self.cy.saturating_sub(p(0, 1));
            }
            'G' | '`' => {
                self.pending_wrap = false;
                self.cx = p(0, 1).saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            'd' => {
                self.pending_wrap = false;
                self.cy = p(0, 1).saturating_sub(1).min(self.rows.saturating_sub(1));
            }
            'H' | 'f' => {
                self.pending_wrap = false;
                self.cy = p(0, 1).saturating_sub(1).min(self.rows.saturating_sub(1));
                self.cx = p(1, 1).saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            'J' => self.erase_display(p0(0)),
            'K' => self.erase_line(p0(0)),
            'L' => self.insert_lines(p(0, 1)),
            'M' => self.delete_lines(p(0, 1)),
            'P' => self.delete_chars(p(0, 1)),
            '@' => self.insert_chars(p(0, 1)),
            'X' => self.erase_chars(p(0, 1)),
            'S' => self.scroll_up(p(0, 1)),
            'T' => self.scroll_down(p(0, 1)),
            'm' => self.apply_sgr(params),
            'r' => {
                let top = p(0, 1).saturating_sub(1);
                let bottom = p(1, self.rows)
                    .saturating_sub(1)
                    .min(self.rows.saturating_sub(1));
                self.set_scroll_region(top, bottom);
            }
            'c' if intermediates.is_empty() && self.replies.len() < 16 => {
                self.replies.push(b"\x1b[?62;22c".to_vec());
            }
            'n' if intermediates.is_empty() && self.replies.len() < 16 => match p0(0) {
                5 => self.replies.push(b"\x1b[0n".to_vec()),
                6 => self
                    .replies
                    .push(format!("\x1b[{};{}R", self.cy + 1, self.cx + 1).into_bytes()),
                _ => {}
            },
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let Some(first) = params.first() else { return };
        let cmd = std::str::from_utf8(first).unwrap_or("");
        match cmd {
            "0" | "2" if params.len() > 1 => {
                let joined: String = params[1..]
                    .iter()
                    .filter_map(|p| std::str::from_utf8(p).ok())
                    .collect::<Vec<_>>()
                    .join(";");
                self.title = joined.chars().take(200).collect();
            }
            "7" if params.len() > 1 => {
                let joined: String = params[1..]
                    .iter()
                    .filter_map(|p| std::str::from_utf8(p).ok())
                    .collect::<Vec<_>>()
                    .join(";");
                if let Some(rest) = joined.strip_prefix("file://") {
                    if let Some(idx) = rest.find('/') {
                        self.cwd = pct_decode_osc7(&rest[idx..]).chars().take(400).collect();
                    }
                }
            }
            _ => {}
        }
    }
}

fn pct_decode_osc7(raw: &str) -> String {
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

/// Pure-Rust `VtEngine` implementation backed by `vte::Parser`.
pub struct RustVtEngine {
    parser: Parser,
    state: GridState,
}

impl RustVtEngine {
    pub fn new(size: PaneSize, max_scrollback: usize) -> Self {
        Self {
            parser: Parser::new(),
            state: GridState::new(size, max_scrollback),
        }
    }
}

impl VtEngine for RustVtEngine {
    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.parser.advance(&mut self.state, b);
        }
    }

    fn resize(&mut self, size: PaneSize) {
        self.state.resize(size);
    }

    fn size(&self) -> PaneSize {
        self.state.size
    }

    fn cursor(&self) -> CursorState {
        CursorState {
            x: self.state.cx as u16,
            y: self.state.cy as u16,
            visible: (self.state.modes & mode_bits::CURSOR_VISIBLE) != 0,
            style: 0,
        }
    }

    fn mode_bits(&self) -> u32 {
        self.state.modes
    }

    fn title(&self) -> &str {
        &self.state.title
    }

    fn cwd(&self) -> &str {
        &self.state.cwd
    }

    fn scrollback_len(&self) -> usize {
        if self.state.in_alt { 0 } else { self.state.scrollback.len() }
    }

    fn viewport_snapshot(&self, seq: u64, include_scrollback: bool) -> ViewportSnapshot {
        build_viewport_snapshot(&self.state, self.cursor(), seq, include_scrollback)
    }

    fn scrollback_slice(&self, before_line: Option<usize>, count: usize) -> (usize, usize, Vec<String>) {
        build_scrollback_slice(&self.state, before_line, count)
    }

    fn plain_text_tail(&self, lines: usize, screen_only: bool) -> String {
        render_text_tail(&self.state, lines, screen_only, false)
    }

    fn ansi_text_tail(&self, lines: usize, screen_only: bool) -> String {
        render_text_tail(&self.state, lines, screen_only, true)
    }

    fn take_pending_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.state.replies)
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
        self.state.cx = (snap.cursor.x as usize).min(self.state.cols.saturating_sub(1));
        self.state.cy = (snap.cursor.y as usize).min(self.state.rows.saturating_sub(1));
        self.state.modes = snap.mode_bits;
        self.state.in_alt = (snap.mode_bits & mode_bits::ALT_SCREEN) != 0;
        if !snap.title.is_empty() {
            self.state.title = snap.title.clone();
        }
        if !snap.cwd.is_empty() {
            self.state.cwd = snap.cwd.clone();
        }
        self.state.replies.clear();
    }

    fn reset(&mut self) {
        let sz = self.state.size;
        let max_sb = self.state.max_scrollback;
        self.parser = Parser::new();
        self.state = GridState::new(sz, max_sb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_snapshot_is_compact_and_preserves_cursor_sgr_and_scrollback() {
        let mut vt = RustVtEngine::new(PaneSize::clamped(80, 24, 640, 384), 5000);
        for i in 0..200 {
            vt.feed(format!("\x1b[38;2;215;119;87mline {i:04} 你好\x1b[0m\r\n").as_bytes());
        }
        vt.feed(b"\x1b[?2004h\x1b]2;kore-v2-test\x07prompt> ");

        assert!(vt.scrollback_len() >= 170);
        assert_eq!(vt.title(), "kore-v2-test");
        assert_ne!(vt.mode_bits() & mode_bits::BRACKETED_PASTE, 0);
        assert_eq!(vt.cursor().x, 8);
        assert_eq!(vt.cursor().y, 23);

        // Viewport-first snapshot omits scrollback -> tiny & sub-millisecond!
        let vp = vt.viewport_snapshot(42, false);
        assert!(vp.scrollback_ansi.is_empty());
        assert_eq!(vp.scrollback_lines, vt.scrollback_len());
        let wire = vp.to_bytes(true).unwrap();
        assert!(wire.len() < 4096, "expected <4 KiB viewport snapshot, got {}", wire.len());

        // Lazy scrollback slice returns exact window
        let (start, total, chunk) = vt.scrollback_slice(None, 50);
        assert_eq!(total, vt.scrollback_len());
        assert_eq!(chunk.len(), 50);
        assert_eq!(start + chunk.len(), total);
    }

    #[test]
    fn alt_screen_isolates_primary_and_restores_cursor() {
        let mut vt = RustVtEngine::new(PaneSize::clamped(80, 10, 640, 160), 500);
        vt.feed(b"primary-line\r\nsecond");
        let saved = vt.cursor();
        vt.feed(b"\x1b[?1049h\x1b[2J\x1b[HALT-TUI");
        assert_ne!(vt.mode_bits() & mode_bits::ALT_SCREEN, 0);
        assert!(vt.plain_text_tail(10, true).contains("ALT-TUI"));
        vt.feed(b"\x1b[?1049l");
        assert_eq!(vt.mode_bits() & mode_bits::ALT_SCREEN, 0);
        assert_eq!(vt.cursor(), saved);
        assert!(vt.plain_text_tail(10, true).contains("primary-line"));
    }

    #[test]
    fn fresh_viewport_has_no_trailing_blank_lines() {
        let mut vt = RustVtEngine::new(PaneSize::clamped(120, 36, 960, 576), 2000);
        // Brand-new blank terminal: 0 lines, 0 CRLFs
        let empty = vt.viewport_snapshot(0, false);
        assert!(empty.viewport_ansi.is_empty());
        assert_eq!(empty.cursor.x, 0);
        assert_eq!(empty.cursor.y, 0);

        // Single prompt line at row 0: ZERO trailing `\r\n`s!
        vt.feed(b"root@kore-host ~ $ ");
        let vp = vt.viewport_snapshot(1, false);
        assert_eq!(vp.viewport_ansi, "root@kore-host ~ $");
        assert!(!vp.viewport_ansi.contains("\r\n"));
        assert_eq!(vp.cursor.x, 19);
        assert_eq!(vp.cursor.y, 0);
        assert_eq!(vt.plain_text_tail(6, true), "root@kore-host ~ $");
    }
}
