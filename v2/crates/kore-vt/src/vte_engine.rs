//! Fast pure-Rust VT100/xterm emulator built on `vte` (zero GIL, sub-ms viewport snapshot).

use std::collections::VecDeque;
use std::fmt::Write as _;

use kore_proto::model::{mode_bits, CursorState, PaneSize};
use kore_proto::snapshot::ViewportSnapshot;
use unicode_width::UnicodeWidthChar;
use vte::{Params, Parser, Perform};

use crate::VtEngine;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Attr {
    fg: Color,
    bg: Color,
    flags: u16, // bit0:bold, bit1:dim, bit2:italic, bit3:underline, bit4:inverse, bit5:strike
}

const ATTR_BOLD: u16 = 1 << 0;
const ATTR_DIM: u16 = 1 << 1;
const ATTR_ITALIC: u16 = 1 << 2;
const ATTR_UNDERLINE: u16 = 1 << 3;
const ATTR_INVERSE: u16 = 1 << 4;
const ATTR_STRIKE: u16 = 1 << 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    ch: char,
    width: u8, // 1 normal, 2 wide lead, 0 wide continuation
    attr: Attr,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            width: 1,
            attr: Attr::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct SavedCursor {
    x: usize,
    y: usize,
    attr: Attr,
    pending_wrap: bool,
}

struct GridState {
    size: PaneSize,
    cols: usize,
    rows: usize,
    primary: Vec<Vec<Cell>>,
    alt: Vec<Vec<Cell>>,
    in_alt: bool,
    scrollback: VecDeque<Vec<Cell>>,
    max_scrollback: usize,
    cx: usize,
    cy: usize,
    pending_wrap: bool,
    attr: Attr,
    saved_primary: Option<SavedCursor>,
    saved_alt: Option<SavedCursor>,
    scroll_top: usize,
    scroll_bottom: usize,
    modes: u32,
    mouse_modes: u8,
    auto_wrap: bool,
    last_char: Option<char>,
    title: String,
    cwd: String,
    replies: Vec<Vec<u8>>,
}

impl GridState {
    fn new(size: PaneSize, max_scrollback: usize) -> Self {
        let cols = (size.cols as usize).max(1);
        let rows = (size.rows as usize).max(1);
        let clamped_size = PaneSize {
            cols: cols as u16,
            rows: rows as u16,
            pixel_w: size.pixel_w,
            pixel_h: size.pixel_h,
        };
        Self {
            size: clamped_size,
            cols,
            rows,
            primary: vec![vec![Cell::default(); cols]; rows],
            alt: vec![vec![Cell::default(); cols]; rows],
            in_alt: false,
            scrollback: VecDeque::with_capacity(max_scrollback.min(2048)),
            max_scrollback,
            cx: 0,
            cy: 0,
            pending_wrap: false,
            attr: Attr::default(),
            saved_primary: None,
            saved_alt: None,
            scroll_top: 0,
            scroll_bottom: rows.saturating_sub(1),
            modes: mode_bits::CURSOR_VISIBLE | mode_bits::AUTO_WRAP,
            mouse_modes: 0,
            auto_wrap: true,
            last_char: None,
            title: String::new(),
            cwd: String::new(),
            replies: Vec::new(),
        }
    }

    fn grid(&self) -> &[Vec<Cell>] {
        if self.in_alt { &self.alt } else { &self.primary }
    }

    fn grid_mut(&mut self) -> &mut Vec<Vec<Cell>> {
        if self.in_alt { &mut self.alt } else { &mut self.primary }
    }

    fn blank_row(&self) -> Vec<Cell> {
        vec![
            Cell {
                ch: ' ',
                width: 1,
                attr: Attr { bg: self.attr.bg, ..Attr::default() },
            };
            self.cols
        ]
    }

    fn scroll_up(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom || self.rows == 0 {
            return;
        }
        let n = count.min(bottom - top + 1);
        for _ in 0..n {
            let blank = self.blank_row();
            let removed = {
                let g = self.grid_mut();
                let r = g.remove(top);
                g.insert(bottom, blank);
                r
            };
            if !self.in_alt && top == 0 && self.max_scrollback > 0 {
                if self.scrollback.len() >= self.max_scrollback {
                    self.scrollback.pop_front();
                }
                self.scrollback.push_back(removed);
            }
        }
    }

    fn scroll_down(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom || self.rows == 0 {
            return;
        }
        let n = count.min(bottom - top + 1);
        for _ in 0..n {
            let blank = self.blank_row();
            let g = self.grid_mut();
            g.remove(bottom);
            g.insert(top, blank);
        }
    }

    fn linefeed(&mut self) {
        self.pending_wrap = false;
        if self.cy == self.scroll_bottom {
            self.scroll_up(1);
        } else if self.cy + 1 < self.rows {
            self.cy += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.pending_wrap = false;
        if self.cy == self.scroll_top {
            self.scroll_down(1);
        } else if self.cy > 0 {
            self.cy -= 1;
        }
    }

    fn put_char(&mut self, c: char) {
        let w = UnicodeWidthChar::width(c).unwrap_or(0);
        if w == 0 {
            return;
        }
        self.last_char = Some(c);
        if self.pending_wrap {
            if self.auto_wrap {
                self.cx = 0;
                self.linefeed();
            } else {
                self.pending_wrap = false;
            }
        }
        if w == 2 && self.cx + 1 >= self.cols && self.cols >= 2 && self.auto_wrap {
            self.cx = 0;
            self.linefeed();
        }
        let y = self.cy.min(self.rows.saturating_sub(1));
        let x = self.cx.min(self.cols.saturating_sub(1));
        let cols = self.cols;
        let attr = self.attr;
        let g = self.grid_mut();
        if let Some(row) = g.get_mut(y) {
            // Clear overlapped wide-char partner if overwriting half of a wide glyph
            if row[x].width == 0 && x > 0 {
                row[x - 1] = Cell::default();
            } else if row[x].width == 2 && x + 1 < cols {
                row[x + 1] = Cell::default();
            }
            row[x] = Cell { ch: c, width: w as u8, attr };
            if w == 2 && x + 1 < cols {
                if row[x + 1].width == 2 && x + 2 < cols {
                    row[x + 2] = Cell::default();
                }
                row[x + 1] = Cell { ch: ' ', width: 0, attr };
            }
        }
        if self.cx + w >= self.cols {
            self.cx = self.cols.saturating_sub(1);
            if self.auto_wrap {
                self.pending_wrap = true;
            }
        } else {
            self.cx += w;
        }
    }

    fn apply_sgr(&mut self, params: &Params) {
        let mut iter = params.iter().peekable();
        if iter.peek().is_none() {
            self.attr = Attr::default();
            return;
        }
        while let Some(p) = iter.next() {
            let code = p.first().copied().unwrap_or(0);
            match code {
                0 => self.attr = Attr::default(),
                1 => self.attr.flags |= ATTR_BOLD,
                2 => self.attr.flags |= ATTR_DIM,
                3 => self.attr.flags |= ATTR_ITALIC,
                4 => {
                    if p.get(1) == Some(&0) {
                        self.attr.flags &= !ATTR_UNDERLINE;
                    } else {
                        self.attr.flags |= ATTR_UNDERLINE;
                    }
                }
                7 => self.attr.flags |= ATTR_INVERSE,
                9 => self.attr.flags |= ATTR_STRIKE,
                22 => self.attr.flags &= !(ATTR_BOLD | ATTR_DIM),
                23 => self.attr.flags &= !ATTR_ITALIC,
                24 => self.attr.flags &= !ATTR_UNDERLINE,
                27 => self.attr.flags &= !ATTR_INVERSE,
                29 => self.attr.flags &= !ATTR_STRIKE,
                30..=37 => self.attr.fg = Color::Indexed((code - 30) as u8),
                39 => self.attr.fg = Color::Default,
                40..=47 => self.attr.bg = Color::Indexed((code - 40) as u8),
                49 => self.attr.bg = Color::Default,
                90..=97 => self.attr.fg = Color::Indexed((code - 90 + 8) as u8),
                100..=107 => self.attr.bg = Color::Indexed((code - 100 + 8) as u8),
                38 | 48 => {
                    let is_fg = code == 38;
                    if p.len() > 1 {
                        // ISO-8613-3 colon subparameters: 38:5:N or 38:2:CS:R:G:B or 38:2:R:G:B
                        match p[1] {
                            5 => {
                                let idx = p.get(2).copied().unwrap_or(0);
                                let col = Color::Indexed(idx.min(255) as u8);
                                if is_fg { self.attr.fg = col } else { self.attr.bg = col }
                            }
                            2 => {
                                let (r, g, b) = if p.len() >= 6 {
                                    (p[3], p[4], p[5])
                                } else {
                                    (
                                        p.get(2).copied().unwrap_or(0),
                                        p.get(3).copied().unwrap_or(0),
                                        p.get(4).copied().unwrap_or(0),
                                    )
                                };
                                let col = Color::Rgb(r.min(255) as u8, g.min(255) as u8, b.min(255) as u8);
                                if is_fg { self.attr.fg = col } else { self.attr.bg = col }
                            }
                            _ => {}
                        }
                    } else {
                        // Standard semicolon parameters: 38;5;N or 38;2;R;G;B
                        let sub = iter.next().and_then(|n| n.first().copied());
                        match sub {
                            Some(5) => {
                                let idx = iter.next().and_then(|n| n.first().copied()).unwrap_or(0);
                                let col = Color::Indexed(idx.min(255) as u8);
                                if is_fg { self.attr.fg = col } else { self.attr.bg = col }
                            }
                            Some(2) => {
                                let r = iter.next().and_then(|n| n.first().copied()).unwrap_or(0);
                                let g = iter.next().and_then(|n| n.first().copied()).unwrap_or(0);
                                let b = iter.next().and_then(|n| n.first().copied()).unwrap_or(0);
                                let col = Color::Rgb(r.min(255) as u8, g.min(255) as u8, b.min(255) as u8);
                                if is_fg { self.attr.fg = col } else { self.attr.bg = col }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn set_dec_mode(&mut self, mode: u16, enabled: bool) {
        let mut toggle = |bit: u32| {
            if enabled {
                self.modes |= bit;
            } else {
                self.modes &= !bit;
            }
        };
        match mode {
            1 => toggle(mode_bits::APP_CURSOR_KEYS),
            7 => {
                self.auto_wrap = enabled;
                toggle(mode_bits::AUTO_WRAP);
            }
            25 => toggle(mode_bits::CURSOR_VISIBLE),
            1000 | 1002 | 1003 => {
                let bit = match mode {
                    1000 => 1u8 << 0,
                    1002 => 1u8 << 1,
                    _ => 1u8 << 2,
                };
                if enabled {
                    self.mouse_modes |= bit;
                } else {
                    self.mouse_modes &= !bit;
                }
                if self.mouse_modes != 0 {
                    self.modes |= mode_bits::MOUSE_ANY;
                } else {
                    self.modes &= !mode_bits::MOUSE_ANY;
                }
            }
            1006 => toggle(mode_bits::MOUSE_SGR),
            1004 => toggle(mode_bits::FOCUS_EVENTS),
            2004 => toggle(mode_bits::BRACKETED_PASTE),
            2026 => toggle(mode_bits::SYNC_OUTPUT),
            1048 => {
                if enabled {
                    let sc = SavedCursor {
                        x: self.cx,
                        y: self.cy,
                        attr: self.attr,
                        pending_wrap: self.pending_wrap,
                    };
                    if self.in_alt {
                        self.saved_alt = Some(sc);
                    } else {
                        self.saved_primary = Some(sc);
                    }
                } else {
                    let sc = if self.in_alt {
                        self.saved_alt.clone()
                    } else {
                        self.saved_primary.clone()
                    };
                    if let Some(sc) = sc {
                        self.cx = sc.x.min(self.cols.saturating_sub(1));
                        self.cy = sc.y.min(self.rows.saturating_sub(1));
                        self.attr = sc.attr;
                        self.pending_wrap = sc.pending_wrap;
                    }
                }
            }
            47 | 1047 | 1049 => {
                if enabled && !self.in_alt {
                    if mode == 1049 {
                        self.saved_primary = Some(SavedCursor {
                            x: self.cx,
                            y: self.cy,
                            attr: self.attr,
                            pending_wrap: self.pending_wrap,
                        });
                    }
                    self.in_alt = true;
                    self.modes |= mode_bits::ALT_SCREEN;
                    if mode == 1049 {
                        self.alt = vec![vec![Cell::default(); self.cols]; self.rows];
                        self.cx = 0;
                        self.cy = 0;
                        self.pending_wrap = false;
                    }
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                } else if !enabled && self.in_alt {
                    self.in_alt = false;
                    self.modes &= !mode_bits::ALT_SCREEN;
                    if mode == 1049 {
                        if let Some(sc) = self.saved_primary.clone() {
                            self.cx = sc.x.min(self.cols.saturating_sub(1));
                            self.cy = sc.y.min(self.rows.saturating_sub(1));
                            self.attr = sc.attr;
                            self.pending_wrap = sc.pending_wrap;
                        }
                    }
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                }
            }
            _ => {}
        }
    }

    fn resize(&mut self, new_size: PaneSize) {
        let nc = (new_size.cols as usize).max(1);
        let nr = (new_size.rows as usize).max(1);
        self.size = PaneSize {
            cols: nc as u16,
            rows: nr as u16,
            pixel_w: new_size.pixel_w,
            pixel_h: new_size.pixel_h,
        };
        if nc == self.cols && nr == self.rows {
            return;
        }
        let cur_cy = self.cy;
        let mut pushed_top = 0usize;
        let mut resize_grid = |old: &[Vec<Cell>], push_overflow: bool| -> Vec<Vec<Cell>> {
            let mut next = Vec::with_capacity(nr);
            // Trim blank bottom rows below cursor before pushing top rows into scrollback
            let skip = if push_overflow && old.len() > nr {
                (cur_cy + 1).saturating_sub(nr).min(old.len() - nr)
            } else {
                0
            };
            if push_overflow && skip > 0 {
                pushed_top = skip;
                if self.max_scrollback > 0 {
                    for row in &old[..skip] {
                        if self.scrollback.len() >= self.max_scrollback {
                            self.scrollback.pop_front();
                        }
                        self.scrollback.push_back(row.clone());
                    }
                }
            }
            for row in old.iter().skip(skip).take(nr) {
                let mut r = row.iter().take(nc).copied().collect::<Vec<_>>();
                if r.last().is_some_and(|c| c.width == 2) {
                    if let Some(last) = r.last_mut() {
                        *last = Cell::default();
                    }
                }
                r.resize(nc, Cell::default());
                next.push(r);
            }
            while next.len() < nr {
                next.push(vec![Cell::default(); nc]);
            }
            next
        };
        let old_primary = std::mem::take(&mut self.primary);
        let old_alt = std::mem::take(&mut self.alt);
        self.primary = resize_grid(&old_primary, !self.in_alt);
        self.alt = resize_grid(&old_alt, false);
        self.cols = nc;
        self.rows = nr;
        if pushed_top > 0 {
            self.cy = self.cy.saturating_sub(pushed_top);
        }
        self.cx = self.cx.min(nc.saturating_sub(1));
        self.cy = self.cy.min(nr.saturating_sub(1));
        self.pending_wrap = false;
        self.scroll_top = 0;
        self.scroll_bottom = nr.saturating_sub(1);
    }
}

impl Perform for GridState {
    fn print(&mut self, c: char) {
        self.put_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x08 => {
                self.pending_wrap = false;
                if self.cx > 0 { self.cx -= 1; }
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
            b'7' => {
                let sc = SavedCursor { x: self.cx, y: self.cy, attr: self.attr, pending_wrap: self.pending_wrap };
                if self.in_alt { self.saved_alt = Some(sc); } else { self.saved_primary = Some(sc); }
            }
            b'8' => {
                let sc = if self.in_alt { self.saved_alt.clone() } else { self.saved_primary.clone() };
                if let Some(sc) = sc {
                    self.cx = sc.x.min(self.cols.saturating_sub(1));
                    self.cy = sc.y.min(self.rows.saturating_sub(1));
                    self.attr = sc.attr;
                    self.pending_wrap = sc.pending_wrap;
                }
            }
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
            params.iter().nth(idx).and_then(|s| s.first().copied()).unwrap_or(0) as usize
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
            's' => {
                let sc = SavedCursor { x: self.cx, y: self.cy, attr: self.attr, pending_wrap: self.pending_wrap };
                if self.in_alt { self.saved_alt = Some(sc); } else { self.saved_primary = Some(sc); }
            }
            'u' => {
                let sc = if self.in_alt { self.saved_alt.clone() } else { self.saved_primary.clone() };
                if let Some(sc) = sc {
                    self.cx = sc.x.min(self.cols.saturating_sub(1));
                    self.cy = sc.y.min(self.rows.saturating_sub(1));
                    self.attr = sc.attr;
                    self.pending_wrap = sc.pending_wrap;
                }
            }
            'C' | 'a' => { self.pending_wrap = false; self.cx = (self.cx + p(0, 1)).min(self.cols.saturating_sub(1)); }
            'D' => { self.pending_wrap = false; self.cx = self.cx.saturating_sub(p(0, 1)); }
            'E' => { self.pending_wrap = false; self.cx = 0; self.cy = (self.cy + p(0, 1)).min(self.rows.saturating_sub(1)); }
            'F' => { self.pending_wrap = false; self.cx = 0; self.cy = self.cy.saturating_sub(p(0, 1)); }
            'G' | '`' => { self.pending_wrap = false; self.cx = p(0, 1).saturating_sub(1).min(self.cols.saturating_sub(1)); }
            'd' => { self.pending_wrap = false; self.cy = p(0, 1).saturating_sub(1).min(self.rows.saturating_sub(1)); }
            'H' | 'f' => {
                self.pending_wrap = false;
                self.cy = p(0, 1).saturating_sub(1).min(self.rows.saturating_sub(1));
                self.cx = p(1, 1).saturating_sub(1).min(self.cols.saturating_sub(1));
            }
            'J' => {
                let mode = p0(0);
                let blank = Cell { ch: ' ', width: 1, attr: Attr { bg: self.attr.bg, ..Attr::default() } };
                let (cx, cy, cols, rows) = (self.cx, self.cy, self.cols, self.rows);
                match mode {
                    0 => {
                        let g = self.grid_mut();
                        if let Some(row) = g.get_mut(cy) {
                            for c in row.iter_mut().skip(cx) { *c = blank; }
                        }
                        for r in g.iter_mut().skip(cy + 1) { r.fill(blank); }
                    }
                    1 => {
                        let g = self.grid_mut();
                        for r in g.iter_mut().take(cy) { r.fill(blank); }
                        if let Some(row) = g.get_mut(cy) {
                            for c in row.iter_mut().take((cx + 1).min(cols)) { *c = blank; }
                        }
                    }
                    2 => {
                        let g = self.grid_mut();
                        for r in g.iter_mut().take(rows) { r.fill(blank); }
                    }
                    3 => {
                        self.scrollback.clear();
                    }
                    _ => {}
                }
            }
            'K' => {
                let mode = p0(0);
                let blank = Cell { ch: ' ', width: 1, attr: Attr { bg: self.attr.bg, ..Attr::default() } };
                let (cx, cy, cols) = (self.cx, self.cy, self.cols);
                if let Some(row) = self.grid_mut().get_mut(cy) {
                    match mode {
                        0 => {
                            repair_wide_at(row, cx);
                            for c in row.iter_mut().skip(cx) { *c = blank; }
                        }
                        1 => {
                            let end = (cx + 1).min(cols);
                            repair_wide_at(row, end);
                            for c in row.iter_mut().take(end) { *c = blank; }
                        }
                        2 => row.fill(blank),
                        _ => {}
                    }
                }
            }
            'L' => {
                self.cx = 0;
                self.pending_wrap = false;
                let n = p(0, 1);
                let cy = self.cy;
                let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
                if cy >= self.scroll_top && cy <= bottom {
                    let blank = self.blank_row();
                    let g = self.grid_mut();
                    for _ in 0..n.min(bottom - cy + 1) {
                        g.remove(bottom);
                        g.insert(cy, blank.clone());
                    }
                }
            }
            'M' => {
                self.cx = 0;
                self.pending_wrap = false;
                let n = p(0, 1);
                let cy = self.cy;
                let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
                if cy >= self.scroll_top && cy <= bottom {
                    let blank = self.blank_row();
                    let g = self.grid_mut();
                    for _ in 0..n.min(bottom - cy + 1) {
                        g.remove(cy);
                        g.insert(bottom, blank.clone());
                    }
                }
            }
            'P' => {
                let n = p(0, 1);
                let (cx, cy, cols) = (self.cx, self.cy, self.cols);
                let blank = Cell { ch: ' ', width: 1, attr: Attr { bg: self.attr.bg, ..Attr::default() } };
                if let Some(row) = self.grid_mut().get_mut(cy) {
                    let del = n.min(cols.saturating_sub(cx));
                    repair_wide_at(row, cx);
                    repair_wide_at(row, cx + del);
                    row.drain(cx..cx + del);
                    row.resize(cols, blank);
                }
            }
            '@' => {
                let n = p(0, 1);
                let (cx, cy, cols) = (self.cx, self.cy, self.cols);
                let blank = Cell { ch: ' ', width: 1, attr: Attr { bg: self.attr.bg, ..Attr::default() } };
                if let Some(row) = self.grid_mut().get_mut(cy) {
                    repair_wide_at(row, cx);
                    let ins = n.min(cols.saturating_sub(cx));
                    for _ in 0..ins { row.insert(cx, blank); }
                    row.truncate(cols);
                    if row.last().is_some_and(|c| c.width == 2) {
                        if let Some(last) = row.last_mut() {
                            *last = blank;
                        }
                    }
                }
            }
            'X' => {
                let n = p(0, 1);
                let (cx, cy, cols) = (self.cx, self.cy, self.cols);
                let blank = Cell { ch: ' ', width: 1, attr: Attr { bg: self.attr.bg, ..Attr::default() } };
                if let Some(row) = self.grid_mut().get_mut(cy) {
                    let end = (cx + n).min(cols);
                    repair_wide_at(row, cx);
                    repair_wide_at(row, end);
                    for c in row.iter_mut().skip(cx).take(end.saturating_sub(cx)) { *c = blank; }
                }
            }
            'S' => self.scroll_up(p(0, 1)),
            'T' => self.scroll_down(p(0, 1)),
            'm' => self.apply_sgr(params),
            'r' => {
                let top = p(0, 1).saturating_sub(1);
                let bottom = p(1, self.rows).saturating_sub(1).min(self.rows.saturating_sub(1));
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                }
                self.cx = 0;
                self.cy = 0;
                self.pending_wrap = false;
            }
            'c' if intermediates.is_empty() && self.replies.len() < 16 => {
                self.replies.push(b"\x1b[?62;22c".to_vec());
            }
            'n' if intermediates.is_empty() && self.replies.len() < 16 => match p0(0) {
                5 => self.replies.push(b"\x1b[0n".to_vec()),
                6 => self.replies.push(format!("\x1b[{};{}R", self.cy + 1, self.cx + 1).into_bytes()),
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

fn repair_wide_at(row: &mut [Cell], idx: usize) {
    if idx > 0 && idx < row.len() && (row[idx].width == 0 || row[idx - 1].width == 2) {
        row[idx - 1] = Cell::default();
        row[idx] = Cell::default();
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

fn row_is_blank(row: &[Cell]) -> bool {
    row.iter()
        .all(|c| c.width == 0 || (c.ch == ' ' && c.attr == Attr::default()))
}

fn serialize_row_plain(row: &[Cell]) -> String {
    let mut s = String::with_capacity(row.len());
    for c in row {
        if c.width > 0 {
            s.push(c.ch);
        }
    }
    let trimmed_len = s.trim_end_matches(' ').len();
    s.truncate(trimmed_len);
    s
}

fn serialize_row_ansi(row: &[Cell]) -> String {
    let mut last_non_default = 0usize;
    for (i, c) in row.iter().enumerate() {
        if c.width > 0 && (c.ch != ' ' || c.attr != Attr::default()) {
            last_non_default = i + 1;
        }
    }
    let mut out = String::with_capacity(last_non_default + 16);
    let mut cur = Attr::default();
    for c in &row[..last_non_default] {
        if c.width == 0 {
            continue;
        }
        if c.attr != cur {
            write_sgr_diff(&mut out, cur, c.attr);
            cur = c.attr;
        }
        out.push(c.ch);
    }
    if cur != Attr::default() {
        out.push_str("\x1b[0m");
    }
    out
}

fn write_sgr_diff(out: &mut String, _from: Attr, to: Attr) {
    if to == Attr::default() {
        out.push_str("\x1b[0m");
        return;
    }
    out.push_str("\x1b[0");
    if to.flags & ATTR_BOLD != 0 { out.push_str(";1"); }
    if to.flags & ATTR_DIM != 0 { out.push_str(";2"); }
    if to.flags & ATTR_ITALIC != 0 { out.push_str(";3"); }
    if to.flags & ATTR_UNDERLINE != 0 { out.push_str(";4"); }
    if to.flags & ATTR_INVERSE != 0 { out.push_str(";7"); }
    if to.flags & ATTR_STRIKE != 0 { out.push_str(";9"); }
    match to.fg {
        Color::Default => {}
        Color::Indexed(n) if n < 8 => { let _ = write!(out, ";{}", 30 + n); }
        Color::Indexed(n) if n < 16 => { let _ = write!(out, ";{}", 90 + (n - 8)); }
        Color::Indexed(n) => { let _ = write!(out, ";38;5;{n}"); }
        Color::Rgb(r, g, b) => { let _ = write!(out, ";38;2;{r};{g};{b}"); }
    }
    match to.bg {
        Color::Default => {}
        Color::Indexed(n) if n < 8 => { let _ = write!(out, ";{}", 40 + n); }
        Color::Indexed(n) if n < 16 => { let _ = write!(out, ";{}", 100 + (n - 8)); }
        Color::Indexed(n) => { let _ = write!(out, ";48;5;{n}"); }
        Color::Rgb(r, g, b) => { let _ = write!(out, ";48;2;{r};{g};{b}"); }
    }
    out.push('m');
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
        let grid = self.state.grid();
        // Trim trailing blank rows below the last non-blank row (and cursor row on primary screen)
        // so fresh terminals NEVER emit dozens of spurious `\r\n` blank lines!
        let last_non_blank = grid.iter().rposition(|r| !row_is_blank(r));
        let emit_count = if self.state.in_alt {
            last_non_blank.map(|idx| idx + 1).unwrap_or(0)
        } else {
            match last_non_blank {
                Some(idx) => idx.max(self.state.cy).min(grid.len().saturating_sub(1)) + 1,
                None if self.state.cy > 0 => self.state.cy.min(grid.len().saturating_sub(1)) + 1,
                None => 0,
            }
        };
        let mut vp = String::with_capacity(emit_count * 64);
        for (i, row) in grid.iter().take(emit_count).enumerate() {
            if i > 0 {
                vp.push_str("\r\n");
            }
            vp.push_str(&serialize_row_ansi(row));
        }
        let scrollback_ansi = if include_scrollback && !self.state.in_alt && !self.state.scrollback.is_empty() {
            let mut sb = String::with_capacity(self.state.scrollback.len() * 48);
            for (i, row) in self.state.scrollback.iter().enumerate() {
                if i > 0 {
                    sb.push_str("\r\n");
                }
                sb.push_str(&serialize_row_ansi(row));
            }
            sb
        } else {
            String::new()
        };
        ViewportSnapshot {
            size: self.state.size,
            cursor: self.cursor(),
            mode_bits: self.state.modes,
            seq,
            scrollback_lines: self.scrollback_len(),
            title: self.state.title.clone(),
            cwd: self.state.cwd.clone(),
            viewport_ansi: vp,
            scrollback_ansi,
        }
    }

    fn scrollback_slice(&self, before_line: Option<usize>, count: usize) -> (usize, usize, Vec<String>) {
        if self.state.in_alt {
            return (0, 0, Vec::new());
        }
        let total = self.state.scrollback.len();
        let end = before_line.unwrap_or(total).min(total);
        let start = end.saturating_sub(count.clamp(1, 2000));
        let lines = self
            .state
            .scrollback
            .range(start..end)
            .map(|r| serialize_row_ansi(r))
            .collect();
        (start, total, lines)
    }

    fn plain_text_tail(&self, lines: usize, screen_only: bool) -> String {
        let keep = lines.max(1);
        let grid = self.state.grid();
        let grid_end = if !self.state.in_alt {
            grid.iter().rposition(|r| !row_is_blank(r)).map(|i| i + 1).unwrap_or(0)
        } else {
            grid.len()
        };
        let used_grid = &grid[..grid_end];
        let mut out = Vec::with_capacity(keep.min(used_grid.len() + self.state.scrollback.len()));
        if !screen_only && !self.state.in_alt {
            let need_sb = keep.saturating_sub(used_grid.len());
            if need_sb > 0 {
                let sb_start = self.state.scrollback.len().saturating_sub(need_sb);
                for r in self.state.scrollback.range(sb_start..) {
                    out.push(serialize_row_plain(r));
                }
            }
        }
        for r in used_grid {
            out.push(serialize_row_plain(r));
        }
        let start = out.len().saturating_sub(keep);
        out[start..].join("\n")
    }

    fn ansi_text_tail(&self, lines: usize, screen_only: bool) -> String {
        let keep = lines.max(1);
        let grid = self.state.grid();
        let grid_end = if !self.state.in_alt {
            grid.iter().rposition(|r| !row_is_blank(r)).map(|i| i + 1).unwrap_or(0)
        } else {
            grid.len()
        };
        let used_grid = &grid[..grid_end];
        let mut out = Vec::with_capacity(keep.min(used_grid.len() + self.state.scrollback.len()));
        if !screen_only && !self.state.in_alt {
            let need_sb = keep.saturating_sub(used_grid.len());
            if need_sb > 0 {
                let sb_start = self.state.scrollback.len().saturating_sub(need_sb);
                for r in self.state.scrollback.range(sb_start..) {
                    out.push(serialize_row_ansi(r));
                }
            }
        }
        for r in used_grid {
            out.push(serialize_row_ansi(r));
        }
        let start = out.len().saturating_sub(keep);
        out[start..].join("\n")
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
