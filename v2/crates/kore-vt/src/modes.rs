//! SGR attribute parsing and DEC private mode handling for `GridState`.

use kore_proto::model::mode_bits;
use vte::Params;

use crate::grid::{
    Attr, Cell, Color, GridState, ATTR_BOLD, ATTR_DIM, ATTR_INVERSE, ATTR_ITALIC, ATTR_STRIKE,
    ATTR_UNDERLINE,
};

impl GridState {
    pub(crate) fn apply_sgr(&mut self, params: &Params) {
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
                                let col = Color::Rgb(
                                    r.min(255) as u8,
                                    g.min(255) as u8,
                                    b.min(255) as u8,
                                );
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
                                let col = Color::Rgb(
                                    r.min(255) as u8,
                                    g.min(255) as u8,
                                    b.min(255) as u8,
                                );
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

    pub(crate) fn set_dec_mode(&mut self, mode: u16, enabled: bool) {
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
                    self.save_cursor();
                } else {
                    self.restore_cursor();
                }
            }
            47 | 1047 | 1049 => {
                if enabled && !self.in_alt {
                    if mode == 1049 {
                        self.save_cursor();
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
                        self.restore_cursor();
                    }
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows.saturating_sub(1);
                }
            }
            _ => {}
        }
    }
}
