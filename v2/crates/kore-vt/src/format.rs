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
    format_selection_with_extras(
        terminal,
        selection,
        emit,
        trim,
        GHOSTTY_FORMATTER_EXTRAS_NONE,
    )
}

pub(crate) fn format_selection_with_extras(
    terminal: GhosttyTerminal,
    selection: Option<GhosttySelection>,
    emit: GhosttyFormatterFormat,
    trim: bool,
    extras: GhosttyFormatterExtras,
) -> String {
    format_selection_opts(terminal, selection, emit, trim, false, extras)
}

pub(crate) fn format_selection_with_options(
    terminal: GhosttyTerminal,
    selection: Option<GhosttySelection>,
    emit: GhosttyFormatterFormat,
    trim: bool,
    unwrap: bool,
    extras: GhosttyFormatterExtras,
) -> String {
    format_selection_opts(terminal, selection, emit, trim, unwrap, extras)
}

pub(crate) fn format_selection_opts(
    terminal: GhosttyTerminal,
    selection: Option<GhosttySelection>,
    emit: GhosttyFormatterFormat,
    trim: bool,
    unwrap: bool,
    extras: GhosttyFormatterExtras,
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

/// Extract a compact, libghostty-generated VT state-restore trailer (`restore_ansi`)
/// to be fed *after* `viewport_ansi` on cross-engine clients (xterm.js, CLI, etc.).
///
/// Uses libghostty's own `TerminalFormatter` over a 1-cell probe so we never maintain
/// a hand-written VT encoder and never duplicate screen text:
/// - Non-default DEC/ANSI modes (stripping alt-screen enter/save-cursor switches that
///   would clear an already-drawn viewport; `mode_bits::ALT_SCREEN` handles that first),
/// - Scrolling region (`DECSTBM` / `DECSLRM`) and `modifyOtherKeys`,
/// - Origin-aware cursor position + pending-wrap state, active SGR pen, OSC 8 hyperlink,
///   DECSCA protection, exact Kitty keyboard protocol flags, and G0–G3 charsets.
pub(crate) fn format_restore_ansi(terminal: GhosttyTerminal) -> String {
    let mut cell = GhosttyGridRef::default();
    let ok = unsafe {
        ghostty_terminal_grid_ref(
            terminal,
            GhosttyPoint::new(GHOSTTY_POINT_TAG_ACTIVE, 0, 0),
            &mut cell,
        ) == GHOSTTY_SUCCESS
    };
    if !ok {
        return String::new();
    }
    let probe = Some(GhosttySelection {
        start: cell,
        end: cell,
        rectangle: false,
    });
    let cell_only = format_selection_with_extras(
        terminal,
        probe,
        GHOSTTY_FORMATTER_FORMAT_VT,
        true,
        GHOSTTY_FORMATTER_EXTRAS_NONE,
    );
    let with_modes = format_selection_with_extras(
        terminal,
        probe,
        GHOSTTY_FORMATTER_FORMAT_VT,
        true,
        GHOSTTY_FORMATTER_EXTRA_MODES,
    );
    let all_extras = GHOSTTY_FORMATTER_EXTRA_MODES
        | GHOSTTY_FORMATTER_EXTRA_SCROLLING_REGION
        | GHOSTTY_FORMATTER_EXTRA_KEYBOARD
        | GHOSTTY_FORMATTER_EXTRA_CURSOR
        | GHOSTTY_FORMATTER_EXTRA_STYLE
        | GHOSTTY_FORMATTER_EXTRA_HYPERLINK
        | GHOSTTY_FORMATTER_EXTRA_PROTECTION
        | GHOSTTY_FORMATTER_EXTRA_KITTY_KEYBOARD
        | GHOSTTY_FORMATTER_EXTRA_CHARSETS;
    let with_all = format_selection_with_extras(
        terminal,
        probe,
        GHOSTTY_FORMATTER_FORMAT_VT,
        true,
        all_extras,
    );

    let raw_modes = with_modes.strip_suffix(&cell_only).unwrap_or("");
    let trailer = with_all.strip_prefix(&with_modes).unwrap_or("");

    // Strip screen-switching DECSETs from `raw_modes` because `restore_snapshot`
    // already entered the alternate screen before drawing `viewport_ansi`.
    let mut filtered_modes = String::with_capacity(raw_modes.len());
    let mut rest = raw_modes;
    while !rest.is_empty() {
        if let Some(after_csi) = rest.strip_prefix("\x1b[") {
            if let Some(end_idx) = after_csi.find(|c: char| ('@'..='~').contains(&c)) {
                let seq = &rest[..2 + end_idx + 1];
                if !matches!(
                    seq,
                    "\x1b[?47h" | "\x1b[?1047h" | "\x1b[?1048h" | "\x1b[?1049h"
                ) {
                    filtered_modes.push_str(seq);
                }
                rest = &rest[2 + end_idx + 1..];
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        filtered_modes.push(ch);
        rest = &rest[ch.len_utf8()..];
    }

    let mut out = String::with_capacity(filtered_modes.len() + trailer.len());
    out.push_str(&filtered_modes);
    out.push_str(trailer);
    out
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn format_capture(
    terminal: GhosttyTerminal,
    cols: u16,
    rows: u16,
    total_rows: usize,
    scrollback_rows: usize,
    in_alt: bool,
    opts: crate::CaptureOptions,
) -> String {
    let emit = match opts.format {
        crate::CaptureFormat::Text => GHOSTTY_FORMATTER_FORMAT_PLAIN,
        crate::CaptureFormat::Html => GHOSTTY_FORMATTER_FORMAT_HTML,
        crate::CaptureFormat::Vt => GHOSTTY_FORMATTER_FORMAT_VT,
    };
    let selection = if opts.screen_only || in_alt {
        selection_for_rows(
            terminal,
            cols,
            GHOSTTY_POINT_TAG_ACTIVE,
            0,
            u32::from(rows.saturating_sub(1)),
        )
    } else if total_rows == 0 {
        return String::new();
    } else if let Some(keep) = opts.lines {
        let keep = keep.max(1);
        let start_y = scrollback_rows.saturating_sub(keep) as u32;
        let end_y = total_rows.saturating_sub(1) as u32;
        selection_for_rows(terminal, cols, GHOSTTY_POINT_TAG_SCREEN, start_y, end_y)
    } else {
        // Full scrollback + active viewport (Rex default).
        None
    };

    // Always trim trailing whitespace per line via GhosttyFormatter when `opts.trim` is set;
    // for HTML emit, return the formatter HTML output verbatim without line splitting.
    let raw = format_selection_opts(
        terminal,
        selection,
        emit,
        opts.trim,
        opts.unwrap,
        GHOSTTY_FORMATTER_EXTRAS_NONE,
    );
    if opts.format == crate::CaptureFormat::Html {
        return raw;
    }

    let mut out_lines: Vec<String> = split_formatted_lines(&raw)
        .into_iter()
        .map(|line| {
            if opts.trim {
                trim_trailing_plain_spaces(&line)
            } else {
                line
            }
        })
        .collect();
    if opts.trim && !in_alt {
        trim_trailing_empty_lines(&mut out_lines);
    }
    if let Some(keep) = opts.lines {
        let keep = keep.max(1);
        let start = out_lines.len().saturating_sub(keep);
        return out_lines[start..].join("\n");
    }
    out_lines.join("\n")
}
