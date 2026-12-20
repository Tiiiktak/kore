//! Integration tests for `kore-vt` backed by official `libghostty-vt 1.1.0`.

use kore_proto::model::{mode_bits, PaneSize};
use kore_vt::{create_engine, libghostty_version, GhosttyVtEngine, VtEngine};

#[test]
fn runtime_version_reports_libghostty_1_1() {
    let ver = libghostty_version();
    assert!(ver.starts_with("1.1"), "unexpected libghostty version: {ver}");
}

#[test]
fn viewport_snapshot_is_compact_and_preserves_cursor_sgr_and_scrollback() {
    let mut vt = create_engine(PaneSize::clamped(80, 24, 640, 384), 5000);
    for i in 0..200 {
        vt.feed(format!("\x1b[38;2;215;119;87mline {i:04} 你好\x1b[0m\r\n").as_bytes());
    }
    vt.feed(b"\x1b[?2004h\x1b]2;kore-v2-test\x07prompt> ");

    assert!(vt.scrollback_len() >= 170, "got sb={}", vt.scrollback_len());
    assert_eq!(vt.title(), "kore-v2-test");
    assert_ne!(vt.mode_bits() & mode_bits::BRACKETED_PASTE, 0);
    assert_eq!(vt.cursor().x, 8);
    assert_eq!(vt.cursor().y, 23);

    let vp = vt.viewport_snapshot(42, false);
    assert!(vp.scrollback_ansi.is_empty());
    assert_eq!(vp.scrollback_lines, vt.scrollback_len());
    let wire = vp.to_bytes(true).unwrap();
    assert!(wire.len() < 4096, "expected <4 KiB viewport snapshot, got {}", wire.len());

    let chunk = vt.scrollback_slice(None, 50, Some(vp.scrollback_epoch));
    assert_eq!(chunk.total_lines, vt.scrollback_len());
    assert_eq!(chunk.base_line, 0);
    assert_eq!(chunk.epoch, vp.scrollback_epoch);
    assert_eq!(chunk.lines.len(), 50);
    assert_eq!(chunk.start_line + chunk.lines.len(), chunk.total_lines);
    assert!(
        chunk.lines.last().unwrap().contains("line 017"),
        "expected newest scrollback near line 017x, got {:?}",
        chunk.lines.last()
    );

    // Legacy epoch-less request returns relative coordinates (base_line=0, epoch=0).
    let legacy = vt.scrollback_slice(None, 50, None);
    assert_eq!(legacy.epoch, 0);
    assert_eq!(legacy.base_line, 0);
    assert_eq!(legacy.lines, chunk.lines);
}

#[test]
fn alt_screen_isolates_primary_and_restores_cursor() {
    let mut vt = GhosttyVtEngine::new(PaneSize::clamped(80, 10, 640, 160), 500);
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
    let mut vt = GhosttyVtEngine::new(PaneSize::clamped(120, 36, 960, 576), 2000);
    let empty = vt.viewport_snapshot(0, false);
    assert!(empty.viewport_ansi.is_empty(), "got {:?}", empty.viewport_ansi);
    assert_eq!(empty.cursor.x, 0);
    assert_eq!(empty.cursor.y, 0);

    vt.feed(b"root@kore-host ~ $ ");
    let vp = vt.viewport_snapshot(1, false);
    assert_eq!(vp.viewport_ansi, "root@kore-host ~ $");
    assert!(!vp.viewport_ansi.contains("\r\n"));
    assert_eq!(vp.cursor.x, 19);
    assert_eq!(vp.cursor.y, 0);
    assert_eq!(vt.plain_text_tail(6, true), "root@kore-host ~ $");
}

#[test]
fn resize_reflow_graphemes_osc7_da1_and_restore_roundtrip() {
    let mut vt = GhosttyVtEngine::new(PaneSize::clamped(40, 10, 320, 160), 1000);
    // Long line wraps at 40 cols, then reflows back to 1 unbroken line at 80 cols!
    vt.feed(b"0123456789abcdefghij0123456789abcdefghijTAIL\r\n");
    vt.feed("中文宽字符 🚀👩‍💻 emoji\r\n".as_bytes());
    vt.feed(b"\x1b]7;file://host/tmp/my%20project\x07");
    vt.feed(b"\x1b[c\x1b[6n");

    assert_eq!(vt.cwd(), "/tmp/my project");
    let replies = vt.take_pending_replies();
    assert!(replies.len() >= 2, "expected DA1 + DSR replies, got {replies:?}");

    vt.resize(PaneSize::clamped(80, 10, 640, 160));
    let reflowed = vt.plain_text_tail(5, true);
    assert!(
        reflowed.contains("0123456789abcdefghij0123456789abcdefghijTAIL"),
        "expected reflowed unbroken line, got {reflowed:?}"
    );
    assert!(reflowed.contains("中文宽字符"), "missing CJK: {reflowed:?}");

    // Full snapshot + restore roundtrip
    vt.feed(b"\x1b]2;restored-title\x07\x1b[?2004h");
    let snap = vt.viewport_snapshot(99, true);
    let mut vt2 = GhosttyVtEngine::new(PaneSize::clamped(80, 10, 640, 160), 1000);
    vt2.restore_snapshot(&snap);
    assert_eq!(vt2.title(), "restored-title");
    assert_eq!(vt2.cwd(), "/tmp/my project");
    assert_ne!(vt2.mode_bits() & mode_bits::BRACKETED_PASTE, 0);
    assert!(vt2.plain_text_tail(5, true).contains("TAIL"));
}

#[test]
fn capture_formats_trim_unwrap_and_full_scrollback() {
    use kore_vt::{CaptureFormat, CaptureOptions};

    let mut vt = GhosttyVtEngine::new(PaneSize::clamped(20, 6, 160, 96), 2000);
    // Emit 240 lines (> old 200-line cap) plus a soft-wrapped 30-char line with color
    for i in 1..=240 {
        vt.feed(format!("L{i:03}\r\n").as_bytes());
    }
    vt.feed(b"\x1b[31m0123456789abcdefghij0123456789\x1b[0m\r\n");

    let full_text = vt.capture(CaptureOptions {
        format: CaptureFormat::Text,
        trim: true,
        unwrap: false,
        lines: None,
        screen_only: false,
    });
    assert!(full_text.contains("L001"), "full scrollback missing L001");
    assert!(full_text.contains("L240"), "full scrollback missing L240");

    let unwrapped = vt.capture(CaptureOptions {
        format: CaptureFormat::Text,
        trim: true,
        unwrap: true,
        lines: None,
        screen_only: false,
    });
    assert!(
        unwrapped.contains("0123456789abcdefghij0123456789"),
        "unwrap did not join soft-wrapped line:\n{unwrapped}"
    );

    let html = vt.capture(CaptureOptions {
        format: CaptureFormat::Html,
        trim: false,
        unwrap: false,
        lines: None,
        screen_only: false,
    });
    assert!(html.contains('<') && html.contains("L001") && html.contains("L240"));

    let vt_out = vt.capture(CaptureOptions {
        format: CaptureFormat::Vt,
        trim: true,
        unwrap: false,
        lines: None,
        screen_only: false,
    });
    assert!(vt_out.contains("\x1b["), "vt capture missing escape sequences");
    assert!(vt_out.contains("L001") && vt_out.contains("L240"));
}
