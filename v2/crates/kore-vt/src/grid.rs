//! Terminal character cell grid, cursor state, scrolling, editing, and resize logic.

use std::collections::VecDeque;

use kore_proto::model::{mode_bits, PaneSize};
use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Attr {
    pub(crate) fg: Color,
    pub(crate) bg: Color,
    pub(crate) flags: u16, // bit0:bold, bit1:dim, bit2:italic, bit3:underline, bit4:inverse, bit5:strike
}

pub(crate) const ATTR_BOLD: u16 = 1 << 0;
pub(crate) const ATTR_DIM: u16 = 1 << 1;
pub(crate) const ATTR_ITALIC: u16 = 1 << 2;
pub(crate) const ATTR_UNDERLINE: u16 = 1 << 3;
pub(crate) const ATTR_INVERSE: u16 = 1 << 4;
pub(crate) const ATTR_STRIKE: u16 = 1 << 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Cell {
    pub(crate) ch: char,
    pub(crate) width: u8, // 1 normal, 2 wide lead, 0 wide continuation
    pub(crate) attr: Attr,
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
pub(crate) struct SavedCursor {
    pub(crate) x: usize,
    pub(crate) y: usize,
    pub(crate) attr: Attr,
    pub(crate) pending_wrap: bool,
}

pub(crate) struct GridState {
    pub(crate) size: PaneSize,
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) primary: Vec<Vec<Cell>>,
    pub(crate) alt: Vec<Vec<Cell>>,
    pub(crate) in_alt: bool,
    pub(crate) scrollback: VecDeque<Vec<Cell>>,
    pub(crate) max_scrollback: usize,
    pub(crate) cx: usize,
    pub(crate) cy: usize,
    pub(crate) pending_wrap: bool,
    pub(crate) attr: Attr,
    pub(crate) saved_primary: Option<SavedCursor>,
    pub(crate) saved_alt: Option<SavedCursor>,
    pub(crate) scroll_top: usize,
    pub(crate) scroll_bottom: usize,
    pub(crate) modes: u32,
    pub(crate) mouse_modes: u8,
    pub(crate) auto_wrap: bool,
    pub(crate) last_char: Option<char>,
    pub(crate) title: String,
    pub(crate) cwd: String,
    pub(crate) replies: Vec<Vec<u8>>,
}

impl GridState {
    pub(crate) fn new(size: PaneSize, max_scrollback: usize) -> Self {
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

    pub(crate) fn grid(&self) -> &[Vec<Cell>] {
        if self.in_alt { &self.alt } else { &self.primary }
    }

    pub(crate) fn grid_mut(&mut self) -> &mut Vec<Vec<Cell>> {
        if self.in_alt { &mut self.alt } else { &mut self.primary }
    }

    pub(crate) fn blank_cell(&self) -> Cell {
        Cell {
            ch: ' ',
            width: 1,
            attr: Attr {
                bg: self.attr.bg,
                ..Attr::default()
            },
        }
    }

    pub(crate) fn blank_row(&self) -> Vec<Cell> {
        vec![self.blank_cell(); self.cols]
    }

    pub(crate) fn save_cursor(&mut self) {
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
    }

    pub(crate) fn restore_cursor(&mut self) {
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

    pub(crate) fn scroll_up(&mut self, count: usize) {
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

    pub(crate) fn scroll_down(&mut self, count: usize) {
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

    pub(crate) fn linefeed(&mut self) {
        self.pending_wrap = false;
        if self.cy == self.scroll_bottom {
            self.scroll_up(1);
        } else if self.cy + 1 < self.rows {
            self.cy += 1;
        }
    }

    pub(crate) fn reverse_index(&mut self) {
        self.pending_wrap = false;
        if self.cy == self.scroll_top {
            self.scroll_down(1);
        } else if self.cy > 0 {
            self.cy -= 1;
        }
    }

    pub(crate) fn put_char(&mut self, c: char) {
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

    pub(crate) fn erase_display(&mut self, mode: usize) {
        let blank = self.blank_cell();
        let (cx, cy, cols, rows) = (self.cx, self.cy, self.cols, self.rows);
        match mode {
            0 => {
                let g = self.grid_mut();
                if let Some(row) = g.get_mut(cy) {
                    for c in row.iter_mut().skip(cx) {
                        *c = blank;
                    }
                }
                for r in g.iter_mut().skip(cy + 1) {
                    r.fill(blank);
                }
            }
            1 => {
                let g = self.grid_mut();
                for r in g.iter_mut().take(cy) {
                    r.fill(blank);
                }
                if let Some(row) = g.get_mut(cy) {
                    for c in row.iter_mut().take((cx + 1).min(cols)) {
                        *c = blank;
                    }
                }
            }
            2 => {
                let g = self.grid_mut();
                for r in g.iter_mut().take(rows) {
                    r.fill(blank);
                }
            }
            3 => self.scrollback.clear(),
            _ => {}
        }
    }

    pub(crate) fn erase_line(&mut self, mode: usize) {
        let blank = self.blank_cell();
        let (cx, cy, cols) = (self.cx, self.cy, self.cols);
        if let Some(row) = self.grid_mut().get_mut(cy) {
            match mode {
                0 => {
                    repair_wide_at(row, cx);
                    for c in row.iter_mut().skip(cx) {
                        *c = blank;
                    }
                }
                1 => {
                    let end = (cx + 1).min(cols);
                    repair_wide_at(row, end);
                    for c in row.iter_mut().take(end) {
                        *c = blank;
                    }
                }
                2 => row.fill(blank),
                _ => {}
            }
        }
    }

    pub(crate) fn insert_lines(&mut self, n: usize) {
        self.cx = 0;
        self.pending_wrap = false;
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

    pub(crate) fn delete_lines(&mut self, n: usize) {
        self.cx = 0;
        self.pending_wrap = false;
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

    pub(crate) fn delete_chars(&mut self, n: usize) {
        let (cx, cy, cols) = (self.cx, self.cy, self.cols);
        let blank = self.blank_cell();
        if let Some(row) = self.grid_mut().get_mut(cy) {
            let del = n.min(cols.saturating_sub(cx));
            repair_wide_at(row, cx);
            repair_wide_at(row, cx + del);
            row.drain(cx..cx + del);
            row.resize(cols, blank);
        }
    }

    pub(crate) fn insert_chars(&mut self, n: usize) {
        let (cx, cy, cols) = (self.cx, self.cy, self.cols);
        let blank = self.blank_cell();
        if let Some(row) = self.grid_mut().get_mut(cy) {
            repair_wide_at(row, cx);
            let ins = n.min(cols.saturating_sub(cx));
            for _ in 0..ins {
                row.insert(cx, blank);
            }
            row.truncate(cols);
            if row.last().is_some_and(|c| c.width == 2) {
                if let Some(last) = row.last_mut() {
                    *last = blank;
                }
            }
        }
    }

    pub(crate) fn erase_chars(&mut self, n: usize) {
        let (cx, cy, cols) = (self.cx, self.cy, self.cols);
        let blank = self.blank_cell();
        if let Some(row) = self.grid_mut().get_mut(cy) {
            let end = (cx + n).min(cols);
            repair_wide_at(row, cx);
            repair_wide_at(row, end);
            for c in row.iter_mut().skip(cx).take(end.saturating_sub(cx)) {
                *c = blank;
            }
        }
    }

    pub(crate) fn set_scroll_region(&mut self, top: usize, bottom: usize) {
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

    pub(crate) fn resize(&mut self, new_size: PaneSize) {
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

pub(crate) fn repair_wide_at(row: &mut [Cell], idx: usize) {
    if idx > 0 && idx < row.len() && (row[idx].width == 0 || row[idx - 1].width == 2) {
        row[idx - 1] = Cell::default();
        row[idx] = Cell::default();
    }
}
