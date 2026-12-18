//! RAII `GhosttyFormatter` wrapper and row-range serialization helpers.

use std::ptr;

use crate::callbacks::{
    split_formatted_lines, trim_trailing_empty_lines, trim_trailing_plain_spaces,
};
use crate::sys::*;

pub(crate) fn selection_for_rows(
    terminal: GhosttyTerminal,
    cols: u16,
    tag: GhosttyPointTag,
    start_y: u32,
    end_y: u32,
) -> Option<GhosttySelection> {
    let max_x = cols.saturating_sub(1);
    let mut start = GhosttyGridRef::default();
    let mut end = GhosttyGridRef::default();
    unsafe {
        if ghostty_terminal_grid_ref(terminal, GhosttyPoint::new(tag, 0, start_y), &mut start)
            != GHOSTTY_SUCCESS
        {
            return None;
        }
        if ghostty_terminal_grid_ref(terminal, GhosttyPoint::new(tag, max_x, end_y), &mut end)
            != GHOSTTY_SUCCESS
        {
            return None;
        }
    }
    Some(GhosttySelection {
        start,
        end,
        rectangle: false,
    })
}

pub(crate) fn format_selection(
    terminal: GhosttyTerminal,
    selection: Option<GhosttySelection>,
    emit: GhosttyFormatterFormat,
    trim: bool,
) -> String {
    let mut fmt: GhosttyFormatter = ptr::null_mut();
    let rc = unsafe { ghostty_formatter_terminal_new(ptr::null(), &mut fmt, terminal) };
    if rc != GHOSTTY_SUCCESS || fmt.is_null() {
        return String::new();
    }
    struct Guard(GhosttyFormatter);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { ghostty_formatter_free(self.0) };
        }
    }
    let _guard = Guard(fmt);

    let unwrap = false;
    let extras: GhosttyFormatterExtras = GHOSTTY_FORMATTER_EXTRAS_NONE;
    unsafe {
        let _ = ghostty_formatter_set(
            fmt,
            GHOSTTY_FORMATTER_OPT_EMIT,
            (&emit as *const GhosttyFormatterFormat).cast(),
        );
        let _ = ghostty_formatter_set(
            fmt,
            GHOSTTY_FORMATTER_OPT_UNWRAP,
            (&unwrap as *const bool).cast(),
        );
        let _ = ghostty_formatter_set(
            fmt,
            GHOSTTY_FORMATTER_OPT_TRIM,
            (&trim as *const bool).cast(),
        );
        let _ = ghostty_formatter_set(
            fmt,
            GHOSTTY_FORMATTER_OPT_EXTRAS,
            (&extras as *const GhosttyFormatterExtras).cast(),
        );
        if let Some(sel) = selection {
            let _ = ghostty_formatter_set(
                fmt,
                GHOSTTY_FORMATTER_OPT_SELECTION,
                (&sel as *const GhosttySelection).cast(),
            );
        }

        let mut out_ptr: *mut u8 = ptr::null_mut();
        let mut out_len: usize = 0;
        let frc = ghostty_formatter_format_alloc(fmt, ptr::null(), &mut out_ptr, &mut out_len);
        if frc != GHOSTTY_SUCCESS || out_ptr.is_null() || out_len == 0 {
            if !out_ptr.is_null() {
                ghostty_free(ptr::null(), out_ptr, out_len);
            }
            return String::new();
        }
        let slice = std::slice::from_raw_parts(out_ptr, out_len);
        let text = String::from_utf8_lossy(slice).into_owned();
        ghostty_free(ptr::null(), out_ptr, out_len);
        text
    }
}

pub(crate) fn format_range_lines(
    terminal: GhosttyTerminal,
    cols: u16,
    tag: GhosttyPointTag,
    start_y: u32,
    end_y: u32,
    emit: GhosttyFormatterFormat,
    trim: bool,
) -> Vec<String> {
    let Some(sel) = selection_for_rows(terminal, cols, tag, start_y, end_y) else {
        return Vec::new();
    };
    let raw = format_selection(terminal, Some(sel), emit, trim);
    split_formatted_lines(&raw)
        .into_iter()
        .map(|line| trim_trailing_plain_spaces(&line))
        .collect()
}

pub(crate) fn format_text_tail(
    terminal: GhosttyTerminal,
    cols: u16,
    rows: u16,
    total_rows: usize,
    scrollback_rows: usize,
    in_alt: bool,
    lines: usize,
    screen_only: bool,
    ansi: bool,
) -> String {
    let keep = lines.max(1);
    let emit = if ansi {
        GHOSTTY_FORMATTER_FORMAT_VT
    } else {
        GHOSTTY_FORMATTER_FORMAT_PLAIN
    };
    let mut out_lines = if screen_only || in_alt {
        format_range_lines(
            terminal,
            cols,
            GHOSTTY_POINT_TAG_ACTIVE,
            0,
            u32::from(rows.saturating_sub(1)),
            emit,
            true,
        )
    } else {
        if total_rows == 0 {
            return String::new();
        }
        let start_y = scrollback_rows.saturating_sub(keep) as u32;
        let end_y = total_rows.saturating_sub(1) as u32;
        format_range_lines(terminal, cols, GHOSTTY_POINT_TAG_SCREEN, start_y, end_y, emit, true)
    };
    if !in_alt {
        trim_trailing_empty_lines(&mut out_lines);
    }
    let start = out_lines.len().saturating_sub(keep);
    out_lines[start..].join("\n")
}
