//! Viewport snapshot, scrollback slice, and plain/ANSI row serialization.

use std::fmt::Write as _;

use kore_proto::model::CursorState;
use kore_proto::snapshot::ViewportSnapshot;

use crate::grid::{
    Attr, Cell, Color, GridState, ATTR_BOLD, ATTR_DIM, ATTR_INVERSE, ATTR_ITALIC, ATTR_STRIKE,
    ATTR_UNDERLINE,
};

pub(crate) fn row_is_blank(row: &[Cell]) -> bool {
    row.iter()
        .all(|c| c.width == 0 || (c.ch == ' ' && c.attr == Attr::default()))
}

pub(crate) fn serialize_row_plain(row: &[Cell]) -> String {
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

pub(crate) fn serialize_row_ansi(row: &[Cell]) -> String {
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

pub(crate) fn write_sgr_diff(out: &mut String, _from: Attr, to: Attr) {
    if to == Attr::default() {
        out.push_str("\x1b[0m");
        return;
    }
    out.push_str("\x1b[0");
    if to.flags & ATTR_BOLD != 0 {
        out.push_str(";1");
    }
    if to.flags & ATTR_DIM != 0 {
        out.push_str(";2");
    }
    if to.flags & ATTR_ITALIC != 0 {
        out.push_str(";3");
    }
    if to.flags & ATTR_UNDERLINE != 0 {
        out.push_str(";4");
    }
    if to.flags & ATTR_INVERSE != 0 {
        out.push_str(";7");
    }
    if to.flags & ATTR_STRIKE != 0 {
        out.push_str(";9");
    }
    match to.fg {
        Color::Default => {}
        Color::Indexed(n) if n < 8 => {
            let _ = write!(out, ";{}", 30 + n);
        }
        Color::Indexed(n) if n < 16 => {
            let _ = write!(out, ";{}", 90 + (n - 8));
        }
        Color::Indexed(n) => {
            let _ = write!(out, ";38;5;{n}");
        }
        Color::Rgb(r, g, b) => {
            let _ = write!(out, ";38;2;{r};{g};{b}");
        }
    }
    match to.bg {
        Color::Default => {}
        Color::Indexed(n) if n < 8 => {
            let _ = write!(out, ";{}", 40 + n);
        }
        Color::Indexed(n) if n < 16 => {
            let _ = write!(out, ";{}", 100 + (n - 8));
        }
        Color::Indexed(n) => {
            let _ = write!(out, ";48;5;{n}");
        }
        Color::Rgb(r, g, b) => {
            let _ = write!(out, ";48;2;{r};{g};{b}");
        }
    }
    out.push('m');
}

pub(crate) fn build_viewport_snapshot(
    state: &GridState,
    cursor: CursorState,
    seq: u64,
    include_scrollback: bool,
) -> ViewportSnapshot {
    let grid = state.grid();
    // Trim trailing blank rows below the last non-blank row (and cursor row on primary screen)
    // so fresh terminals NEVER emit dozens of spurious `\r\n` blank lines!
    let last_non_blank = grid.iter().rposition(|r| !row_is_blank(r));
    let emit_count = if state.in_alt {
        last_non_blank.map(|idx| idx + 1).unwrap_or(0)
    } else {
        match last_non_blank {
            Some(idx) => idx.max(state.cy).min(grid.len().saturating_sub(1)) + 1,
            None if state.cy > 0 => state.cy.min(grid.len().saturating_sub(1)) + 1,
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
    let scrollback_ansi = if include_scrollback && !state.in_alt && !state.scrollback.is_empty() {
        let mut sb = String::with_capacity(state.scrollback.len() * 48);
        for (i, row) in state.scrollback.iter().enumerate() {
            if i > 0 {
                sb.push_str("\r\n");
            }
            sb.push_str(&serialize_row_ansi(row));
        }
        sb
    } else {
        String::new()
    };
    let scrollback_lines = if state.in_alt { 0 } else { state.scrollback.len() };
    ViewportSnapshot {
        size: state.size,
        cursor,
        mode_bits: state.modes,
        seq,
        scrollback_lines,
        title: state.title.clone(),
        cwd: state.cwd.clone(),
        viewport_ansi: vp,
        scrollback_ansi,
    }
}

pub(crate) fn build_scrollback_slice(
    state: &GridState,
    before_line: Option<usize>,
    count: usize,
) -> (usize, usize, Vec<String>) {
    if state.in_alt {
        return (0, 0, Vec::new());
    }
    let total = state.scrollback.len();
    let end = before_line.unwrap_or(total).min(total);
    let start = end.saturating_sub(count.clamp(1, 2000));
    let lines = state
        .scrollback
        .range(start..end)
        .map(|r| serialize_row_ansi(r))
        .collect();
    (start, total, lines)
}

pub(crate) fn render_text_tail(
    state: &GridState,
    lines: usize,
    screen_only: bool,
    ansi: bool,
) -> String {
    let keep = lines.max(1);
    let grid = state.grid();
    let grid_end = if !state.in_alt {
        grid.iter()
            .rposition(|r| !row_is_blank(r))
            .map(|i| i + 1)
            .unwrap_or(0)
    } else {
        grid.len()
    };
    let used_grid = &grid[..grid_end];
    let serialize: fn(&[Cell]) -> String = if ansi {
        serialize_row_ansi
    } else {
        serialize_row_plain
    };
    let mut out = Vec::with_capacity(keep.min(used_grid.len() + state.scrollback.len()));
    if !screen_only && !state.in_alt {
        let need_sb = keep.saturating_sub(used_grid.len());
        if need_sb > 0 {
            let sb_start = state.scrollback.len().saturating_sub(need_sb);
            for r in state.scrollback.range(sb_start..) {
                out.push(serialize(r));
            }
        }
    }
    for r in used_grid {
        out.push(serialize(r));
    }
    let start = out.len().saturating_sub(keep);
    out[start..].join("\n")
}
