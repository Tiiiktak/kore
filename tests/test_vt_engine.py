"""Unit tests for authoritative server-side VtEngine and streaming OSC 7 parser.

Uses stdlib unittest.TestCase only (zero third-party dependencies).
"""

from __future__ import annotations

import os
import socket
import sys
import unittest

SRC_DIR = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "src")
if SRC_DIR not in sys.path:
    sys.path.insert(0, SRC_DIR)

from kore.protocols.binary_wire import (
    MODE_ALT_SCREEN,
    MODE_BRACKETED_PASTE,
    MODE_CURSOR_VISIBLE,
    MODE_MOUSE_ANY,
    MODE_MOUSE_SGR,
)
from kore.protocols.osc7 import Osc7Tracker, parse_osc7_payload
from kore.protocols.vt_engine import (
    MODE_KITTY_KB,
    MODE_SYNC_OUTPUT,
    SGR_BOLD,
    SGR_DIM,
    SGR_INVERSE,
    SGR_ITALIC,
    SGR_UNDERLINE,
    GhosttyVtEngine,
    StdlibVtEngine,
    create_vt_engine,
)


class TestOsc7Parser(unittest.TestCase):
    def test_streaming_bel_st_percent_decode_and_host_validation(self) -> None:
        local_host = socket.gethostname()
        tracker = Osc7Tracker(local_hosts={"", "localhost", local_host})

        # 1. BEL-terminated local path with percent-encoded spaces & UTF-8 split across chunks
        seq1 = f"\x1b]7;file://{local_host}/tmp/my%20project/%E4%B8%AD%E6%96%87\x07".encode("utf-8")
        got = []
        for idx in range(0, len(seq1), 5):
            got.extend(tracker.feed_bytes(seq1[idx : idx + 5], now_mono=10.0))
        self.assertEqual(len(got), 1)
        self.assertEqual(got[0].path, "/tmp/my project/中文")
        self.assertTrue(got[0].is_local)
        self.assertEqual(tracker.current_cwd, "/tmp/my project/中文")
        self.assertTrue(tracker.is_ground_state())

        # 2. ST-terminated empty host (file:///var/tmp)
        recs2 = tracker.feed_bytes(b"noise\x1b]7;file:///var/tmp/\x1b\\more", now_mono=20.0)
        self.assertEqual(len(recs2), 1)
        self.assertEqual(recs2[0].path, "/var/tmp")
        self.assertEqual(recs2[0].host, "")
        self.assertTrue(recs2[0].is_local)
        self.assertEqual(tracker.current_cwd, "/var/tmp")

        # 3. Remote SSH host is parsed with is_local=False and does not overwrite local current_cwd
        recs3 = tracker.feed_bytes(b"\x1b]7;file://gpu-node-99/workspace/repo\x07", now_mono=30.0)
        self.assertEqual(len(recs3), 1)
        self.assertEqual(recs3[0].path, "/workspace/repo")
        self.assertEqual(recs3[0].host, "gpu-node-99")
        self.assertFalse(recs3[0].is_local)
        self.assertEqual(tracker.last_cwd, "/workspace/repo")
        self.assertEqual(tracker.current_cwd, "/var/tmp")

        # 4. Control / BiDi chars stripped; non-file schemes & NUL rejected
        self.assertIsNone(parse_osc7_payload("http://localhost/tmp"))
        self.assertIsNone(parse_osc7_payload("file://localhost/tmp/bad%00path"))
        bidi_rec = parse_osc7_payload("file://localhost/tmp/ok\u202esafe", local_hosts={"localhost"})
        self.assertIsNotNone(bidi_rec)
        assert bidi_rec is not None
        self.assertEqual(bidi_rec.path, "/tmp/oksafe")

        # 5. Oversized sequence recovers cleanly back to ground state on terminator
        junk = b"\x1b]7;file://localhost/" + (b"a" * 5000) + b"\x07\x1b]7;file://localhost/tmp/after\x07"
        recs5 = tracker.feed_bytes(junk, now_mono=40.0)
        self.assertEqual(len(recs5), 1)
        self.assertEqual(recs5[0].path, "/tmp/after")
        self.assertTrue(tracker.is_ground_state())


class TestStdlibVtEngine(unittest.TestCase):
    def test_sgr_attributes_16_256_and_24bit_rgb(self) -> None:
        vt = StdlibVtEngine(cols=40, rows=10)
        # Bold + italic + underline + 256 fg (196) + 24-bit RGB bg (10,20,30)
        vt.feed(b"\x1b[1;3;4;38;5;196;48;2;10;20;30mA")
        # Colon subparam RGB fg + dim + inverse
        vt.feed(b"\x1b[0;2;7;38:2::255:128:64;48:5:22mB")
        # Reset
        vt.feed(b"\x1b[0mC")

        ch_a, st_a, w_a = vt.get_cell(0, 0)
        self.assertEqual((ch_a, w_a), ("A", 1))
        self.assertEqual(st_a[0], SGR_BOLD | SGR_ITALIC | SGR_UNDERLINE)
        self.assertEqual(st_a[1], 196)
        self.assertEqual(st_a[2], (10, 20, 30))

        ch_b, st_b, _ = vt.get_cell(1, 0)
        self.assertEqual(ch_b, "B")
        self.assertEqual(st_b[0], SGR_DIM | SGR_INVERSE)
        self.assertEqual(st_b[1], (255, 128, 64))
        self.assertEqual(st_b[2], 22)

        ch_c, st_c, _ = vt.get_cell(2, 0)
        self.assertEqual(ch_c, "C")
        self.assertEqual(st_c, (0, None, None))

    def test_alt_screen_1049_preserves_primary_and_saved_cursor(self) -> None:
        vt = StdlibVtEngine(cols=30, rows=5)
        vt.feed(b"PRIMARY_LINE_0\r\nPRIMARY_LINE_1")
        prim_cursor = vt.cursor
        self.assertEqual(prim_cursor, (14, 1))
        self.assertFalse(vt.in_alt_screen)

        # Enter alt screen (?1049h) -> clean grid, cursor at (0, 0), alt mode bit set
        vt.feed(b"\x1b[?1049h")
        self.assertTrue(vt.in_alt_screen)
        self.assertTrue(vt.mode_bits() & MODE_ALT_SCREEN)
        self.assertEqual(vt.cursor, (0, 0))
        self.assertEqual(vt.get_viewport_lines()[0], "")

        # Write full-screen TUI frame in alt screen & scroll inside alt screen
        vt.feed(b"\x1b[3;5HALT_TUI_BOX\n\n\n\n\nALT_BOTTOM")
        # Alt screen MUST NEVER push lines into primary scrollback!
        self.assertEqual(vt.scrollback_len, 0)

        # Leave alt screen (?1049l) -> primary screen & cursor restored!
        vt.feed(b"\x1b[?1049l")
        self.assertFalse(vt.in_alt_screen)
        self.assertEqual(vt.cursor, prim_cursor)
        lines = vt.get_viewport_lines()
        self.assertEqual(lines[0], "PRIMARY_LINE_0")
        self.assertEqual(lines[1], "PRIMARY_LINE_1")

    def test_decstbm_scroll_region_and_dectcem_and_decsc(self) -> None:
        vt = StdlibVtEngine(cols=20, rows=6)
        vt.feed(b"HDR\r\nR1\r\nR2\r\nR3\r\nR4\r\nFTR")
        # Save cursor (DECSC), set scroll region rows 2..5 (1-indexed -> 1..4 zero-indexed)
        vt.feed(b"\x1b7\x1b[2;5r")
        self.assertEqual(vt.scroll_region, (1, 4))
        self.assertEqual(vt.cursor, (0, 0))

        # Move to bottom of scroll region (row 5 = index 4) and emit LF -> scrolls ONLY rows 1..4!
        vt.feed(b"\x1b[5;1H\nNEW_IN_REGION")
        lines = vt.get_viewport_lines()
        self.assertEqual(lines[0], "HDR")
        self.assertEqual(lines[1], "R2")
        self.assertEqual(lines[2], "R3")
        self.assertEqual(lines[3], "R4")
        self.assertEqual(lines[4], "NEW_IN_REGION")
        self.assertEqual(lines[5], "FTR")

        # DECTCEM hide/show cursor & DECRC restore
        vt.feed(b"\x1b[?25l")
        self.assertFalse(vt.cursor_visible)
        self.assertFalse(vt.mode_bits() & MODE_CURSOR_VISIBLE)
        vt.feed(b"\x1b8\x1b[?25h")
        self.assertTrue(vt.cursor_visible)
        self.assertTrue(vt.mode_bits() & MODE_CURSOR_VISIBLE)
        self.assertEqual(vt.cursor, (3, 5))

    def test_kitty_keyboard_stack_and_modes(self) -> None:
        vt = StdlibVtEngine(cols=40, rows=10)
        self.assertEqual(vt.kitty_kb_flags, 0)
        vt.feed(b"\x1b[>1u\x1b[>5u")
        self.assertEqual(vt.kitty_kb_flags, 5)
        self.assertTrue(vt.mode_bits() & MODE_KITTY_KB)

        # Query Kitty keyboard flags
        vt.feed(b"\x1b[?u")
        self.assertEqual(vt.pending_device_replies(), [b"\x1b[?5u"])

        # Pop 1 -> back to 1; pop 1 -> back to 0
        vt.feed(b"\x1b[<1u")
        self.assertEqual(vt.kitty_kb_flags, 1)
        vt.feed(b"\x1b[<u")
        self.assertEqual(vt.kitty_kb_flags, 0)
        self.assertFalse(vt.mode_bits() & MODE_KITTY_KB)

        # Bracketed paste, mouse tracking, focus, Mode 2026, Mode 2027, OSC 2 title
        vt.feed(b"\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?2026h\x1b[?2027h\x1b]2;Kore Agent\x07")
        self.assertTrue(vt.bracketed_paste)
        self.assertEqual(vt.mouse_mode, 1002)
        self.assertTrue(vt.mouse_sgr)
        self.assertTrue(vt.focus_reporting)
        self.assertTrue(vt.mode_2026)
        self.assertTrue(vt.mode_2027)
        self.assertEqual(vt.title, "Kore Agent")
        bits = vt.mode_bits()
        self.assertTrue(bits & MODE_BRACKETED_PASTE)
        self.assertTrue(bits & MODE_MOUSE_ANY)
        self.assertTrue(bits & MODE_MOUSE_SGR)
        self.assertTrue(bits & MODE_SYNC_OUTPUT)

    def test_device_queries_da1_dsr_cpr_and_decrqm(self) -> None:
        vt = StdlibVtEngine(cols=80, rows=24)
        vt.feed(b"\x1b[7;15H")  # row 7, col 15 (1-indexed -> cx=14, cy=6)
        vt.feed(b"\x1b[?2026h\x1b[?2004h")
        vt.feed(
            b"\x1b[c"          # DA1
            b"\x1b[5n"         # DSR 5
            b"\x1b[6n"         # DSR 6 (CPR)
            b"\x1b[?2026$p"    # DECRQM 2026 (set -> 1)
            b"\x1b[?2027$p"    # DECRQM 2027 (reset -> 2)
            b"\x1b[?2004$p"    # DECRQM 2004 (set -> 1)
            b"\x1b[?1004$p"    # DECRQM 1004 (reset -> 2)
            b"\x1b[?9999$p"    # DECRQM unknown (-> 0)
        )
        replies = vt.pending_device_replies()
        self.assertEqual(
            replies,
            [
                b"\x1b[?62;22c",
                b"\x1b[0n",
                b"\x1b[7;15R",
                b"\x1b[?2026;1$y",
                b"\x1b[?2027;2$y",
                b"\x1b[?2004;1$y",
                b"\x1b[?1004;2$y",
                b"\x1b[?9999;0$y",
            ],
        )
        # Second call returns empty after consumption
        self.assertEqual(vt.pending_device_replies(), [])

    def test_mode_2026_snapshot_roundtrip_primary_and_alt_screen(self) -> None:
        # 1. Primary screen with scrollback, SGR, scroll region, modes, title, exact cursor
        vt1 = StdlibVtEngine(cols=32, rows=4, max_scrollback=100)
        for i in range(6):
            vt1.feed(f"\x1b[38;5;{100 + i}mline-{i}\r\n".encode("utf-8"))
        vt1.feed(b"\x1b[1;38;2;20;200;80mACTIVE\x1b[0m")
        vt1.feed(b"\x1b[2;3r\x1b[?2004h\x1b[?2027h\x1b[?1000h\x1b[?1006h\x1b[>3u\x1b]2;Dev Shell\x07")
        vt1.feed(b"\x1b[2;12H\x1b[?25l")

        snap = vt1.serialize_vt_snapshot(include_scrollback=True)
        self.assertTrue(snap.startswith(b"\x1b[?2026h"))
        self.assertTrue(snap.endswith(b"\x1b[?2026l"))

        vt2 = StdlibVtEngine(cols=32, rows=4, max_scrollback=100)
        vt2.feed(snap)

        self.assertEqual(vt2.get_scrollback_lines(), vt1.get_scrollback_lines())
        self.assertEqual(vt2.get_viewport_lines(), vt1.get_viewport_lines())
        self.assertEqual(vt2.cursor, vt1.cursor)
        self.assertEqual(vt2.cursor_visible, vt1.cursor_visible)
        self.assertEqual(vt2.scroll_region, vt1.scroll_region)
        self.assertEqual(vt2.bracketed_paste, vt1.bracketed_paste)
        self.assertEqual(vt2.mode_2027, vt1.mode_2027)
        self.assertEqual(vt2.mouse_mode, vt1.mouse_mode)
        self.assertEqual(vt2.mouse_sgr, vt1.mouse_sgr)
        self.assertEqual(vt2.kitty_kb_flags, vt1.kitty_kb_flags)
        self.assertEqual(vt2.title, vt1.title)
        self.assertEqual(vt2.get_cell(0, 3), vt1.get_cell(0, 3))

        # 2. Viewport-only recovery snapshot MUST NOT emit CSI 3 J (preserves client scrollback!)
        rec_snap = vt1.serialize_vt_snapshot(include_scrollback=False)
        self.assertTrue(rec_snap.startswith(b"\x1b[?2026h"))
        self.assertTrue(rec_snap.endswith(b"\x1b[?2026l"))
        self.assertNotIn(b"\x1b[3J", rec_snap)

        # 3. Alt-screen roundtrip preserves alt grid + cursor AND underlying primary grid
        vt1.feed(b"\x1b[?1049h\x1b[1;1H\x1b[31mCLAUDE_TUI\x1b[0m\x1b[3;9H\x1b[?25h")
        alt_snap = vt1.serialize_vt_snapshot(include_scrollback=True)
        vt3 = StdlibVtEngine(cols=32, rows=4, max_scrollback=100)
        vt3.feed(alt_snap)
        self.assertTrue(vt3.in_alt_screen)
        self.assertEqual(vt3.cursor, (8, 2))
        self.assertTrue(vt3.cursor_visible)
        self.assertEqual(vt3.get_viewport_lines()[0], "CLAUDE_TUI")
        self.assertEqual(vt3.get_cell(0, 0)[1][1], 1)  # SGR red fg

    def test_ground_state_tracking_and_resize_with_wide_chars(self) -> None:
        vt = StdlibVtEngine(cols=10, rows=4)
        self.assertTrue(vt.is_ground_state())

        # Partial CSI -> not ground state until final byte
        vt.feed(b"\x1b[38;2;255")
        self.assertFalse(vt.is_ground_state())
        vt.feed(b";0;0m")
        self.assertTrue(vt.is_ground_state())

        # Partial UTF-8 CJK char -> not ground state until final byte
        cjk = "中文".encode("utf-8")
        vt.feed(cjk[:2])
        self.assertFalse(vt.is_ground_state())
        vt.feed(cjk[2:])
        self.assertTrue(vt.is_ground_state())
        self.assertEqual(vt.get_cell(0, 0)[0], "中")
        self.assertEqual(vt.get_cell(0, 0)[2], 2)
        self.assertEqual(vt.get_cell(1, 0)[2], 0)
        self.assertEqual(vt.cursor, (4, 0))

        # Resize narrower right across the 2nd wide char (cols=3 cuts "文" at col 2..3)
        vt.feed(b"\r\nL1\r\nL2\r\nL3")
        vt.resize(3, 2)
        self.assertEqual((vt.cols, vt.rows), (3, 2))
        # Shrinking rows from 4 -> 2 with cursor at row 3 pushes top 2 rows to scrollback
        self.assertEqual(vt.scrollback_len, 2)
        # Orphaned wide char half on col 2 must be replaced cleanly with blank
        sb0 = vt.get_scrollback_lines()[0]
        self.assertEqual(sb0, "中")
        self.assertEqual(vt.get_viewport_lines(), ["L2", "L3"])

    def test_wire_snapshot_scrollback_push_exact_fidelity_and_alt_preservation(self) -> None:
        from kore.protocols.vt_engine import DEFAULT_MAX_SCROLLBACK

        self.assertEqual(DEFAULT_MAX_SCROLLBACK, 10000)
        rows = 12
        for k in (1, 5, 11, 12, 13, 40):
            vt1 = StdlibVtEngine(cols=40, rows=rows)
            # Emit k + rows lines so exactly k lines scroll into vt1._scrollback
            total = k + rows
            for i in range(total):
                end = "\r\n" if i < total - 1 else ""
                vt1.feed(f"SB_LINE_{i:04d}{end}".encode("utf-8"))
            self.assertEqual(vt1.scrollback_len, k, f"setup mismatch for k={k}")

            viewport_b, scrollback_b = vt1.serialize_viewport_and_scrollback()
            self.assertTrue(scrollback_b)

            # Replicate exact frontend applyDecodedSnapshot() sequence:
            # prefix + scrollback + \x1b[0m + (rows - 1) * \r\n + viewport
            vt2 = StdlibVtEngine(cols=40, rows=rows)
            vt2.feed(b"\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?7l\x1b[?1049l\x1b[2J\x1b[3J\x1b[H")
            vt2.feed(scrollback_b)
            vt2.feed(b"\x1b[0m" + b"\r\n" * (rows - 1))
            vt2.feed(viewport_b)

            self.assertEqual(
                vt2.get_scrollback_lines(),
                vt1.get_scrollback_lines(),
                f"scrollback mismatch for k={k}",
            )
            self.assertEqual(
                vt2.get_viewport_lines(),
                vt1.get_viewport_lines(),
                f"viewport mismatch for k={k}",
            )

        # Entering alt-screen MUST still emit primary scrollback so quitting vim/less preserves history
        vt_alt = StdlibVtEngine(cols=40, rows=rows)
        for i in range(rows + 8):
            vt_alt.feed(f"PRIMARY_{i:03d}\r\n".encode("utf-8"))
        vt_alt.feed(b"\x1b[?1049h\x1b[1;1HALT_SCREEN_BODY")
        vp_alt, sb_alt = vt_alt.serialize_viewport_and_scrollback()
        self.assertTrue(sb_alt)

        vt_alt2 = StdlibVtEngine(cols=40, rows=rows)
        vt_alt2.feed(b"\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?7l\x1b[?1049l\x1b[2J\x1b[3J\x1b[H")
        vt_alt2.feed(sb_alt)
        vt_alt2.feed(b"\x1b[0m" + b"\r\n" * (rows - 1))
        vt_alt2.feed(vp_alt)
        self.assertTrue(vt_alt2.in_alt_screen)
        self.assertEqual(vt_alt2.get_viewport_lines()[0], "ALT_SCREEN_BODY")
        vt_alt2.feed(b"\x1b[?1049l")
        self.assertEqual(vt_alt2.get_scrollback_lines(), vt_alt.get_scrollback_lines())

    def test_alt_screen_viewport_and_scrollback_preserves_primary_viewport_and_cursor(self) -> None:
        rows = 8
        vt1 = StdlibVtEngine(cols=40, rows=rows)
        for i in range(rows + 4):
            vt1.feed(f"PRIM_{i:02d}\r\n".encode("utf-8"))
        # Write visible primary viewport line and place primary cursor at (7, 4)
        vt1.feed(b"\x1b[5;1HPRIMARY_ROW4_TEXT\x1b[5;8H")
        self.assertEqual(vt1.cursor, (7, 4))
        expected_prim_vp = vt1.get_viewport_lines()
        expected_prim_sb = vt1.get_scrollback_lines()

        # Enter alt screen (?1049h) as vim/less would
        vt1.feed(b"\x1b[?1049h\x1b[1;1HVIM_ALT_HEADER\x1b[3;4H")
        self.assertTrue(vt1.in_alt_screen)
        self.assertEqual(vt1.cursor, (3, 2))

        vp_b, sb_b = vt1.serialize_viewport_and_scrollback()
        self.assertTrue(sb_b)
        self.assertNotIn(b"\x1b[3J", vp_b)

        # Replay onto fresh emulator (exact frontend applyDecodedSnapshot sequence)
        vt2 = StdlibVtEngine(cols=40, rows=rows)
        vt2.feed(b"\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?7l\x1b[?1049l\x1b[2J\x1b[3J\x1b[H")
        vt2.feed(sb_b)
        vt2.feed(b"\x1b[0m" + b"\r\n" * (rows - 1))
        vt2.feed(vp_b)
        self.assertTrue(vt2.in_alt_screen)
        self.assertEqual(vt2.get_viewport_lines()[0], "VIM_ALT_HEADER")
        self.assertEqual(vt2.cursor, (3, 2))

        # Exiting alt screen (?1049l) MUST restore primary scrollback, primary viewport, AND primary cursor!
        vt2.feed(b"\x1b[?1049l")
        self.assertFalse(vt2.in_alt_screen)
        self.assertEqual(vt2.get_scrollback_lines(), expected_prim_sb)
        self.assertEqual(vt2.get_viewport_lines(), expected_prim_vp)
        self.assertEqual(vt2.cursor, (7, 4))

    def test_modes_mouse_disable_before_enable_and_kitty_stack_always_cleared(self) -> None:
        from kore.protocols.vt_engine import MAX_KITTY_STACK_DEPTH

        pop_all = f"\x1b[<{MAX_KITTY_STACK_DEPTH}u".encode("ascii")

        # Server has mouse_mode=1000, mouse_sgr=True, and EMPTY kitty stack
        srv = StdlibVtEngine(cols=40, rows=6)
        srv.feed(b"\x1b[?1000h\x1b[?1006h")
        rec_snap = srv.serialize_vt_snapshot(include_scrollback=False)

        # Disabled mouse 'l' modes MUST appear BEFORE active '?1000h'
        idx_1000h = rec_snap.index(b"\x1b[?1000h")
        idx_1002l = rec_snap.index(b"\x1b[?1002l")
        idx_1003l = rec_snap.index(b"\x1b[?1003l")
        self.assertLess(idx_1002l, idx_1000h)
        self.assertLess(idx_1003l, idx_1000h)

        # Kitty stack pop MUST be emitted even when server stack is empty
        self.assertIn(pop_all, rec_snap)

        # Client stranded in Kitty CSI u mode & mouse 1003 converges cleanly after recovery_paint
        cli = StdlibVtEngine(cols=40, rows=6)
        cli.feed(b"\x1b[>5u\x1b[>3u\x1b[?1003h")
        self.assertEqual(cli.kitty_kb_flags, 3)
        cli.feed(rec_snap)
        self.assertEqual(cli.kitty_kb_flags, 0)
        self.assertEqual(cli.mouse_mode, 1000)
        self.assertTrue(cli.mouse_sgr)

        # When server has non-empty kitty stack [1, 5], pop_all precedes pushes and stack converges exactly
        srv.feed(b"\x1b[>1u\x1b[>5u")
        snap2 = srv.serialize_vt_snapshot(include_scrollback=False)
        self.assertLess(snap2.index(pop_all), snap2.index(b"\x1b[>1u\x1b[>5u"))
        cli.feed(b"\x1b[>7u\x1b[>2u")
        cli.feed(snap2)
        self.assertEqual(cli.kitty_kb_flags, 5)
        cli.feed(b"\x1b[<1u")
        self.assertEqual(cli.kitty_kb_flags, 1)
        cli.feed(b"\x1b[<1u")
        self.assertEqual(cli.kitty_kb_flags, 0)

    def test_wide_cjk_orphaned_halves_cleaned_in_el_dch_ich_ech(self) -> None:
        def _assert_wide_invariant(vt: StdlibVtEngine, y: int = 0) -> None:
            for x in range(vt.cols):
                _, _, w = vt.get_cell(x, y)
                if w == 2:
                    self.assertLess(x + 1, vt.cols, f"orphaned w==2 at right edge col={x}")
                    self.assertEqual(vt.get_cell(x + 1, y)[2], 0, f"w==2 missing w==0 at col={x+1}")
                elif w == 0:
                    self.assertGreater(x, 0, "orphaned w==0 at col=0")
                    self.assertEqual(vt.get_cell(x - 1, y)[2], 2, f"w==0 missing w==2 at col={x-1}")

        # 1. EL mode 0 starting on continuation half (col 2 of "A中文B" -> A@0, 中@1..2, 文@3..4, B@5)
        vt = StdlibVtEngine(cols=8, rows=2)
        vt.feed("A中文B".encode("utf-8"))
        vt.feed(b"\x1b[1;3H\x1b[0K")  # cx=2 (right half of '中')
        _assert_wide_invariant(vt)
        self.assertEqual(vt.get_cell(1, 0)[0], " ")
        self.assertEqual(vt.get_viewport_lines()[0], "A")

        # 2. EL mode 1 ending on lead half (col 3 = '文')
        vt = StdlibVtEngine(cols=8, rows=2)
        vt.feed("A中文B".encode("utf-8"))
        vt.feed(b"\x1b[1;4H\x1b[1K")  # cx=3 (lead half of '文')
        _assert_wide_invariant(vt)
        self.assertEqual(vt.get_cell(4, 0)[0], " ")
        self.assertEqual(vt.get_viewport_lines()[0], "     B")

        # 3. ECH spanning across both '中' right half (cx=2) and '文' lead half (cx=3)
        vt = StdlibVtEngine(cols=8, rows=2)
        vt.feed("A中文B".encode("utf-8"))
        vt.feed(b"\x1b[1;3H\x1b[2X")  # erase cols 2..3
        _assert_wide_invariant(vt)
        self.assertEqual(vt.get_cell(1, 0)[0], " ")
        self.assertEqual(vt.get_cell(4, 0)[0], " ")
        self.assertEqual(vt.get_viewport_lines()[0], "A    B")

        # 4. DCH cutting both '中' right half (cx=2) and '文' lead half (cx=3)
        vt = StdlibVtEngine(cols=8, rows=2)
        vt.feed("A中文B".encode("utf-8"))
        vt.feed(b"\x1b[1;3H\x1b[2P")  # delete cols 2..3
        _assert_wide_invariant(vt)
        self.assertEqual(vt.get_cell(1, 0)[0], " ")
        self.assertEqual(vt.get_cell(2, 0)[0], " ")
        self.assertEqual(vt.get_viewport_lines()[0], "A  B")

        # 5. ICH on continuation half (cx=2) AND ICH pushing wide char across right edge cols-1
        vt = StdlibVtEngine(cols=6, rows=2)
        vt.feed("A中文".encode("utf-8"))  # A@0, 中@1..2, 文@3..4, blank@5
        vt.feed(b"\x1b[1;3H\x1b[1@")  # insert 1 at cx=2 (right half of '中') -> splits '中' AND pushes '文' to 4..5
        _assert_wide_invariant(vt)
        self.assertEqual(vt.get_cell(1, 0)[0], " ")
        self.assertEqual(vt.get_cell(3, 0)[0], " ")

        # Now insert 1 more at col 0 so '文' (at 4..5) shifts to col 5 (cols - 1) -> orphaned w==2 MUST be cleared!
        vt.feed(b"\x1b[1;1H\x1b[1@")
        _assert_wide_invariant(vt)
        self.assertEqual(vt.get_cell(5, 0), (" ", (0, None, None), 1))

    def test_factory_falls_back_cleanly_to_stdlib(self) -> None:
        eng = create_vt_engine(cols=80, rows=24, prefer_ghostty=True)
        self.assertEqual((eng.cols, eng.rows), (80, 24))
        if not GhosttyVtEngine.is_available():
            self.assertEqual(eng.backend_name, "stdlib")
        eng.close()


if __name__ == "__main__":
    unittest.main()
