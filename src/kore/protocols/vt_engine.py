"""Authoritative server-side VT100/xterm terminal emulator (100% Python stdlib).

Provides:
- ``VtEngine``: pluggable abstract terminal state machine interface
- ``StdlibVtEngine``: zero-dependency VT100/xterm emulator tracking primary &
  alternate screen grids, bounded scrollback ring, exact cursor ``(cx, cy)``,
  saved cursor (``DECSC``/``DECRC``), SGR attributes (bold/dim/italic/underline/
  blink/inverse/hidden/strike + 16/256/24-bit RGB colors), scroll region
  (``DECSTBM``), cursor visibility (``DECTCEM ?25``), bracketed paste
  (``?2004``), mouse tracking (``?1000/?1002/?1003/?1006``), focus reporting
  (``?1004``), DEC Mode 2026 (``?2026`` synchronized output), DEC Mode 2027
  (``?2027`` grapheme clustering), Kitty keyboard flag stack
  (``CSI > flags u`` / ``CSI < u`` / ``CSI = flags;mode u`` / ``CSI ? u``),
  ``OSC 0/2`` window title, parser ground-state detection, atomic Mode-2026
  snapshot serialization, and detached device query replies (``DA1``/``DA2``/
  ``DSR 5``/``DSR 6`` CPR/``DECRQM``/Kitty KB).
- ``GhosttyVtEngine``: optional runtime ``ctypes`` wrapper for ``libghostty-vt``
  (``libghostty-vt.so.1`` / ``.dylib``) when installed on the host, falling back
  transparently to ``StdlibVtEngine``.
"""

from __future__ import annotations

import abc
from collections import deque
import ctypes
import os
import unicodedata
from typing import Any, Optional, Tuple, Union

from kore.protocols.binary_wire import (
    MODE_ALT_SCREEN,
    MODE_BRACKETED_PASTE,
    MODE_CURSOR_VISIBLE,
    MODE_MOUSE_ANY,
    MODE_MOUSE_SGR,
)
from kore.protocols.osc7501 import sanitize_text

# Extended snapshot mode_bits (bits 6..7 in uint8 wire mode_bits)
MODE_KITTY_KB = 1 << 6
MODE_SYNC_OUTPUT = 1 << 7

# SGR attribute flag bits
SGR_BOLD = 1 << 0
SGR_DIM = 1 << 1
SGR_ITALIC = 1 << 2
SGR_UNDERLINE = 1 << 3
SGR_BLINK = 1 << 4
SGR_INVERSE = 1 << 5
SGR_HIDDEN = 1 << 6
SGR_STRIKE = 1 << 7

# Style = (flags_bitmask, fg_color, bg_color)
# Color = None (default) | int (0..255 indexed) | tuple[int, int, int] (24-bit RGB)
ColorVal = Optional[Union[int, Tuple[int, int, int]]]
SgrStyle = Tuple[int, ColorVal, ColorVal]
# Cell = (char, style, width) where width: 1=normal, 2=wide lead, 0=wide continuation
Cell = Tuple[str, SgrStyle, int]

DEFAULT_STYLE: SgrStyle = (0, None, None)
BLANK_CELL: Cell = (" ", DEFAULT_STYLE, 1)

DEFAULT_MAX_SCROLLBACK = 10000
MAX_KITTY_STACK_DEPTH = 16
MAX_PENDING_DEVICE_REPLIES = 64

# Parser states
_ST_GROUND = 0
_ST_ESC = 1
_ST_ESC_INT = 2
_ST_CSI = 3
_ST_OSC = 4
_ST_OSC_ESC = 5
_ST_STR = 6
_ST_STR_ESC = 7

_MAX_CSI_LEN = 1024
_MAX_OSC_LEN = 4096
_MAX_STR_LEN = 65536


def _char_cell_width(ch: str) -> int:
    """Return terminal cell width (0 combining, 1 narrow, 2 wide)."""
    cp = ord(ch)
    if cp < 0x20 or cp == 0x7F:
        return 0
    if cp < 0x7F:
        return 1
    if unicodedata.combining(ch):
        return 0
    cat = unicodedata.category(ch)
    if cat in ("Mn", "Me", "Cf"):
        return 0
    eaw = unicodedata.east_asian_width(ch)
    if eaw in ("W", "F"):
        return 2
    return 1


def _sgr_params_for_style(style: SgrStyle) -> list[str]:
    """Return full SGR parameter tokens (assuming clean reset state) for *style*."""
    flags, fg, bg = style
    params: list[str] = []
    if flags & SGR_BOLD:
        params.append("1")
    if flags & SGR_DIM:
        params.append("2")
    if flags & SGR_ITALIC:
        params.append("3")
    if flags & SGR_UNDERLINE:
        params.append("4")
    if flags & SGR_BLINK:
        params.append("5")
    if flags & SGR_INVERSE:
        params.append("7")
    if flags & SGR_HIDDEN:
        params.append("8")
    if flags & SGR_STRIKE:
        params.append("9")

    if fg is not None:
        if isinstance(fg, tuple):
            params.append(f"38;2;{fg[0]};{fg[1]};{fg[2]}")
        elif 0 <= fg <= 7:
            params.append(str(30 + fg))
        elif 8 <= fg <= 15:
            params.append(str(90 + (fg - 8)))
        else:
            params.append(f"38;5;{fg}")

    if bg is not None:
        if isinstance(bg, tuple):
            params.append(f"48;2;{bg[0]};{bg[1]};{bg[2]}")
        elif 0 <= bg <= 7:
            params.append(str(40 + bg))
        elif 8 <= bg <= 15:
            params.append(str(100 + (bg - 8)))
        else:
            params.append(f"48;5;{bg}")

    return params


def _emit_sgr_transition(prev: SgrStyle, cur: SgrStyle) -> str:
    """Emit minimal SGR escape sequence transitioning from *prev* to *cur*."""
    if prev == cur:
        return ""
    if cur == DEFAULT_STYLE:
        return "\x1b[0m"
    params = _sgr_params_for_style(cur)
    if prev == DEFAULT_STYLE:
        return f"\x1b[{';'.join(params)}m" if params else ""
    return f"\x1b[0;{';'.join(params)}m" if params else "\x1b[0m"


def _serialize_row(row: list[Cell], *, trim_trailing: bool = True) -> str:
    """Serialize one screen row with inline SGR transitions."""
    end = len(row)
    if trim_trailing:
        while end > 0:
            ch, st, w = row[end - 1]
            if ch == " " and st == DEFAULT_STYLE and w == 1:
                end -= 1
            else:
                break
    if end == 0:
        return ""

    out: list[str] = []
    cur_style = DEFAULT_STYLE
    for idx in range(end):
        ch, st, w = row[idx]
        if w == 0:
            # Trailing continuation cell of a wide char already emitted
            continue
        if st != cur_style:
            out.append(_emit_sgr_transition(cur_style, st))
            cur_style = st
        out.append(ch)
    if cur_style != DEFAULT_STYLE:
        out.append("\x1b[0m")
    return "".join(out)


def _row_plain_text(row: list[Cell]) -> str:
    """Extract trimmed plain text of one screen row."""
    chars = [ch for ch, _st, w in row if w != 0]
    return "".join(chars).rstrip(" ")


class VtEngine(abc.ABC):
    """Pluggable authoritative server-side VT terminal engine interface."""

    @property
    @abc.abstractmethod
    def backend_name(self) -> str: ...

    @property
    @abc.abstractmethod
    def cols(self) -> int: ...

    @property
    @abc.abstractmethod
    def rows(self) -> int: ...

    @property
    @abc.abstractmethod
    def cursor(self) -> tuple[int, int]: ...

    @property
    @abc.abstractmethod
    def in_alt_screen(self) -> bool: ...

    @property
    @abc.abstractmethod
    def cursor_visible(self) -> bool: ...

    @property
    @abc.abstractmethod
    def bracketed_paste(self) -> bool: ...

    @property
    @abc.abstractmethod
    def mouse_mode(self) -> int: ...

    @property
    @abc.abstractmethod
    def mouse_sgr(self) -> bool: ...

    @property
    @abc.abstractmethod
    def focus_reporting(self) -> bool: ...

    @property
    @abc.abstractmethod
    def mode_2026(self) -> bool: ...

    @property
    @abc.abstractmethod
    def mode_2027(self) -> bool: ...

    @property
    @abc.abstractmethod
    def kitty_kb_flags(self) -> int: ...

    @property
    @abc.abstractmethod
    def title(self) -> str: ...

    @property
    @abc.abstractmethod
    def scroll_region(self) -> tuple[int, int]: ...

    @abc.abstractmethod
    def feed(self, data: bytes) -> None: ...

    @abc.abstractmethod
    def resize(self, cols: int, rows: int) -> None: ...

    @abc.abstractmethod
    def is_ground_state(self) -> bool: ...

    @abc.abstractmethod
    def pending_device_replies(self, *, consume: bool = True) -> list[bytes]: ...

    @abc.abstractmethod
    def serialize_vt_snapshot(self, *, include_scrollback: bool = True) -> bytes: ...

    @abc.abstractmethod
    def serialize_viewport_and_scrollback(
        self, *, max_scrollback_bytes: int = 4 * 1024 * 1024
    ) -> tuple[bytes, bytes]: ...

    @abc.abstractmethod
    def hydrate_from_snapshot(
        self,
        *,
        cols: int,
        rows: int,
        viewport: bytes,
        scrollback: bytes = b"",
        mode_bits: int | None = None,
        cx: int | None = None,
        cy: int | None = None,
    ) -> None: ...

    @abc.abstractmethod
    def get_viewport_lines(self) -> list[str]: ...

    @abc.abstractmethod
    def get_scrollback_lines(self) -> list[str]: ...

    @abc.abstractmethod
    def get_cell(self, x: int, y: int) -> Cell: ...

    def mode_bits(self) -> int:
        """Compute standard binary_wire mode_bits (excluding termios bit 5)."""
        bits = 0
        if self.in_alt_screen:
            bits |= MODE_ALT_SCREEN
        if self.cursor_visible:
            bits |= MODE_CURSOR_VISIBLE
        if self.mouse_mode != 0:
            bits |= MODE_MOUSE_ANY
        if self.mouse_sgr:
            bits |= MODE_MOUSE_SGR
        if self.bracketed_paste:
            bits |= MODE_BRACKETED_PASTE
        if self.kitty_kb_flags != 0:
            bits |= MODE_KITTY_KB
        if self.mode_2026:
            bits |= MODE_SYNC_OUTPUT
        return bits

    def close(self) -> None:
        """Release any native resources held by the engine."""


class _SavedCursor:
    __slots__ = ("cx", "cy", "style", "origin_mode", "auto_wrap", "pending_wrap")

    def __init__(
        self,
        cx: int = 0,
        cy: int = 0,
        style: SgrStyle = DEFAULT_STYLE,
        origin_mode: bool = False,
        auto_wrap: bool = True,
        pending_wrap: bool = False,
    ) -> None:
        self.cx = cx
        self.cy = cy
        self.style = style
        self.origin_mode = origin_mode
        self.auto_wrap = auto_wrap
        self.pending_wrap = pending_wrap


class StdlibVtEngine(VtEngine):
    """Pure Python stdlib VT100/xterm terminal emulator."""

    def __init__(
        self,
        cols: int = 120,
        rows: int = 36,
        *,
        max_scrollback: int = DEFAULT_MAX_SCROLLBACK,
    ) -> None:
        self._cols = max(1, min(500, int(cols)))
        self._rows = max(1, min(300, int(rows)))
        self._max_scrollback = max(0, int(max_scrollback))

        # Primary and alternate screen buffers
        self._primary: list[list[Cell]] = self._make_grid(self._cols, self._rows)
        self._alt: list[list[Cell]] = self._make_grid(self._cols, self._rows)
        self._in_alt: bool = False
        self._scrollback: deque[list[Cell]] = deque(maxlen=self._max_scrollback)

        # Active cursor & style
        self._cx: int = 0
        self._cy: int = 0
        self._pending_wrap: bool = False
        self._style: SgrStyle = DEFAULT_STYLE
        self._last_char: str = ""

        # Saved cursors (DECSC/DECRC and ?1049)
        self._saved_primary = _SavedCursor()
        self._saved_alt = _SavedCursor()
        self._alt_saved_primary_cursor = _SavedCursor()

        # Scroll region (0-indexed inclusive)
        self._scroll_top: int = 0
        self._scroll_bottom: int = self._rows - 1
        self._saved_primary_scroll: tuple[int, int] = (0, self._rows - 1)

        # DEC private & terminal modes
        self._app_cursor_keys: bool = False  # ?1
        self._origin_mode: bool = False      # ?6
        self._auto_wrap: bool = True         # ?7
        self._cursor_visible: bool = True    # ?25
        self._mouse_mode: int = 0            # 0 | 1000 | 1002 | 1003
        self._mouse_sgr: bool = False        # ?1006
        self._focus_reporting: bool = False  # ?1004
        self._bracketed_paste: bool = False  # ?2004
        self._mode_2026: bool = False        # ?2026
        self._mode_2027: bool = False        # ?2027

        # Kitty keyboard protocol stacks (separate primary & alt)
        self._kitty_primary: list[int] = []
        self._kitty_alt: list[int] = []

        # Window title (OSC 0 / 2)
        self._title: str = ""

        # Pending device replies for detached mode
        self._device_replies: deque[bytes] = deque(maxlen=MAX_PENDING_DEVICE_REPLIES)

        # Streaming VT & UTF-8 parser state
        self._state: int = _ST_GROUND
        self._csi_buf = bytearray()
        self._osc_buf = bytearray()
        self._str_len: int = 0
        self._utf8_buf = bytearray()
        self._utf8_expected: int = 0

    @staticmethod
    def _make_grid(cols: int, rows: int, fill: Cell = BLANK_CELL) -> list[list[Cell]]:
        return [[fill] * cols for _ in range(rows)]

    def _blank_cell(self) -> Cell:
        bg = self._style[2]
        if bg is None:
            return BLANK_CELL
        return (" ", (0, None, bg), 1)

    @property
    def _grid(self) -> list[list[Cell]]:
        return self._alt if self._in_alt else self._primary

    @property
    def _kitty_stack(self) -> list[int]:
        return self._kitty_alt if self._in_alt else self._kitty_primary

    # ------------------------------------------------------------------ properties

    @property
    def backend_name(self) -> str:
        return "stdlib"

    @property
    def cols(self) -> int:
        return self._cols

    @property
    def rows(self) -> int:
        return self._rows

    @property
    def cursor(self) -> tuple[int, int]:
        return (self._cx, self._cy)

    @property
    def in_alt_screen(self) -> bool:
        return self._in_alt

    @property
    def cursor_visible(self) -> bool:
        return self._cursor_visible

    @property
    def bracketed_paste(self) -> bool:
        return self._bracketed_paste

    @property
    def mouse_mode(self) -> int:
        return self._mouse_mode

    @property
    def mouse_sgr(self) -> bool:
        return self._mouse_sgr

    @property
    def focus_reporting(self) -> bool:
        return self._focus_reporting

    @property
    def mode_2026(self) -> bool:
        return self._mode_2026

    @property
    def mode_2027(self) -> bool:
        return self._mode_2027

    @property
    def kitty_kb_flags(self) -> int:
        stack = self._kitty_stack
        return stack[-1] if stack else 0

    @property
    def title(self) -> str:
        return self._title

    @property
    def scroll_region(self) -> tuple[int, int]:
        return (self._scroll_top, self._scroll_bottom)

    @property
    def style(self) -> SgrStyle:
        return self._style

    @property
    def scrollback_len(self) -> int:
        return len(self._scrollback)

    def is_ground_state(self) -> bool:
        return self._state == _ST_GROUND and not self._utf8_buf

    def pending_device_replies(self, *, consume: bool = True) -> list[bytes]:
        replies = list(self._device_replies)
        if consume:
            self._device_replies.clear()
        return replies

    def get_cell(self, x: int, y: int) -> Cell:
        if 0 <= y < self._rows and 0 <= x < self._cols:
            return self._grid[y][x]
        return BLANK_CELL

    def get_viewport_lines(self) -> list[str]:
        return [_row_plain_text(r) for r in self._grid]

    def get_scrollback_lines(self) -> list[str]:
        return [_row_plain_text(r) for r in self._scrollback]

    # ------------------------------------------------------------------ reset & resize

    def reset(self) -> None:
        self._primary = self._make_grid(self._cols, self._rows)
        self._alt = self._make_grid(self._cols, self._rows)
        self._in_alt = False
        self._cx = 0
        self._cy = 0
        self._pending_wrap = False
        self._style = DEFAULT_STYLE
        self._last_char = ""
        self._saved_primary = _SavedCursor()
        self._saved_alt = _SavedCursor()
        self._scroll_top = 0
        self._scroll_bottom = self._rows - 1
        self._saved_primary_scroll = (0, self._rows - 1)
        self._app_cursor_keys = False
        self._origin_mode = False
        self._auto_wrap = True
        self._cursor_visible = True
        self._mouse_mode = 0
        self._mouse_sgr = False
        self._focus_reporting = False
        self._bracketed_paste = False
        self._mode_2026 = False
        self._mode_2027 = False
        self._kitty_primary.clear()
        self._kitty_alt.clear()
        self._state = _ST_GROUND
        self._csi_buf.clear()
        self._osc_buf.clear()
        self._utf8_buf.clear()
        self._utf8_expected = 0

    @staticmethod
    def _resize_row(row: list[Cell], new_cols: int) -> list[Cell]:
        cur_len = len(row)
        if cur_len == new_cols:
            return list(row)
        if cur_len < new_cols:
            return row + [BLANK_CELL] * (new_cols - cur_len)
        trimmed = list(row[:new_cols])
        # Avoid orphaned leading half of a wide char on the right edge
        if trimmed and trimmed[-1][2] == 2:
            trimmed[-1] = BLANK_CELL
        return trimmed

    def resize(self, cols: int, rows: int) -> None:
        new_cols = max(1, min(500, int(cols)))
        new_rows = max(1, min(300, int(rows)))
        if new_cols == self._cols and new_rows == self._rows:
            return

        # Resize primary screen: push overflow top lines above cursor to scrollback if shrinking
        prim = [self._resize_row(r, new_cols) for r in self._primary]
        if new_rows < self._rows:
            drop = self._rows - new_rows
            if not self._in_alt:
                # Preserve cursor row by scrolling top rows into scrollback when cursor is below new_rows
                scroll_off = max(0, self._cy - (new_rows - 1))
                scroll_off = min(drop, scroll_off)
                if scroll_off > 0 and self._max_scrollback > 0:
                    for i in range(scroll_off):
                        self._scrollback.append(prim[i])
                prim = prim[scroll_off : scroll_off + new_rows]
                self._cy = max(0, min(new_rows - 1, self._cy - scroll_off))
            else:
                prim = prim[:new_rows]
        elif new_rows > self._rows:
            extra = new_rows - self._rows
            prim.extend([BLANK_CELL] * new_cols for _ in range(extra))
        self._primary = prim

        # Resize alt screen
        alt = [self._resize_row(r, new_cols) for r in self._alt]
        if new_rows < self._rows:
            alt = alt[:new_rows]
        elif new_rows > self._rows:
            alt.extend([BLANK_CELL] * new_cols for _ in range(new_rows - self._rows))
        self._alt = alt

        self._cols = new_cols
        self._rows = new_rows
        self._cx = max(0, min(new_cols - 1, self._cx))
        self._cy = max(0, min(new_rows - 1, self._cy))
        self._pending_wrap = False
        self._scroll_top = 0
        self._scroll_bottom = new_rows - 1
        self._saved_primary_scroll = (0, new_rows - 1)
        for saved in (self._saved_primary, self._saved_alt, self._alt_saved_primary_cursor):
            saved.cx = max(0, min(new_cols - 1, saved.cx))
            saved.cy = max(0, min(new_rows - 1, saved.cy))
            saved.pending_wrap = False

    # ------------------------------------------------------------------ feeding bytes

    def feed(self, data: bytes) -> None:
        if not data:
            return
        i = 0
        n = len(data)
        while i < n:
            if self._state == _ST_GROUND and not self._utf8_buf:
                b = data[i]
                # Fast path: contiguous printable ASCII run
                if 0x20 <= b <= 0x7E:
                    j = i + 1
                    while j < n and 0x20 <= data[j] <= 0x7E:
                        j += 1
                    self._put_ascii_run(data[i:j].decode("ascii"))
                    i = j
                    continue
                if b == 0x1B:
                    self._state = _ST_ESC
                    i += 1
                    continue
                if b < 0x20:
                    self._handle_c0(b)
                    i += 1
                    continue
                if b == 0x7F:
                    i += 1
                    continue
                # Start UTF-8 multi-byte sequence
                self._feed_utf8_byte(b)
                i += 1
                continue

            b = data[i]
            i += 1

            if self._state == _ST_GROUND:
                # Completing an in-flight UTF-8 sequence
                if b < 0x80:
                    # Interrupted UTF-8: emit replacement and reprocess ASCII byte
                    self._utf8_buf.clear()
                    self._utf8_expected = 0
                    self._put_char("\ufffd", 1)
                    i -= 1
                else:
                    self._feed_utf8_byte(b)
                continue

            # Cancel (CAN/SUB) aborts any escape sequence back to ground
            if b in (0x18, 0x1A):
                self._state = _ST_GROUND
                self._csi_buf.clear()
                self._osc_buf.clear()
                self._str_len = 0
                continue

            if self._state == _ST_ESC:
                self._handle_esc_byte(b)
            elif self._state == _ST_ESC_INT:
                # Consume final byte of 2-byte ESC sequence (e.g. ESC ( B)
                if 0x20 <= b <= 0x2F:
                    pass
                else:
                    self._state = _ST_GROUND
            elif self._state == _ST_CSI:
                if b == 0x1B:
                    self._csi_buf.clear()
                    self._state = _ST_ESC
                elif 0x40 <= b <= 0x7E:
                    self._dispatch_csi(bytes(self._csi_buf), chr(b))
                    self._csi_buf.clear()
                    self._state = _ST_GROUND
                elif b < 0x20:
                    self._handle_c0(b)
                else:
                    if len(self._csi_buf) < _MAX_CSI_LEN:
                        self._csi_buf.append(b)
                    else:
                        self._csi_buf.clear()
                        self._state = _ST_GROUND
            elif self._state == _ST_OSC:
                if b == 0x07:
                    self._dispatch_osc(bytes(self._osc_buf))
                    self._osc_buf.clear()
                    self._state = _ST_GROUND
                elif b == 0x1B:
                    self._state = _ST_OSC_ESC
                else:
                    if len(self._osc_buf) < _MAX_OSC_LEN:
                        self._osc_buf.append(b)
            elif self._state == _ST_OSC_ESC:
                if b == 0x5C:  # '\\' ST
                    self._dispatch_osc(bytes(self._osc_buf))
                    self._osc_buf.clear()
                    self._state = _ST_GROUND
                elif b == 0x5D:  # immediate new OSC
                    self._osc_buf.clear()
                    self._state = _ST_OSC
                else:
                    self._osc_buf.clear()
                    self._handle_esc_byte(b)
            elif self._state == _ST_STR:
                if b == 0x1B:
                    self._state = _ST_STR_ESC
                else:
                    self._str_len += 1
                    if self._str_len > _MAX_STR_LEN:
                        self._str_len = 0
                        self._state = _ST_GROUND
            elif self._state == _ST_STR_ESC:
                if b == 0x5C:  # ST
                    self._str_len = 0
                    self._state = _ST_GROUND
                elif b == 0x1B:
                    self._state = _ST_STR_ESC
                else:
                    self._state = _ST_STR

    def _feed_utf8_byte(self, b: int) -> None:
        if not self._utf8_buf:
            if (b & 0xE0) == 0xC0:
                self._utf8_expected = 2
                self._utf8_buf.append(b)
            elif (b & 0xF0) == 0xE0:
                self._utf8_expected = 3
                self._utf8_buf.append(b)
            elif (b & 0xF8) == 0xF0:
                self._utf8_expected = 4
                self._utf8_buf.append(b)
            else:
                self._put_char("\ufffd", 1)
            return

        if (b & 0xC0) != 0x80:
            self._utf8_buf.clear()
            self._utf8_expected = 0
            self._put_char("\ufffd", 1)
            # Re-evaluate byte as new lead if valid
            if b >= 0xC0:
                self._feed_utf8_byte(b)
            return

        self._utf8_buf.append(b)
        if len(self._utf8_buf) >= self._utf8_expected:
            raw = bytes(self._utf8_buf)
            self._utf8_buf.clear()
            self._utf8_expected = 0
            try:
                ch = raw.decode("utf-8")
            except UnicodeDecodeError:
                ch = "\ufffd"
            if ch:
                w = _char_cell_width(ch)
                self._put_char(ch, w)

    # ------------------------------------------------------------------ character output

    def _put_ascii_run(self, text: str) -> None:
        grid = self._grid
        cols = self._cols
        style = self._style
        auto_wrap = self._auto_wrap
        for ch in text:
            if self._pending_wrap:
                if auto_wrap:
                    self._cx = 0
                    self._linefeed()
                self._pending_wrap = False
            row = grid[self._cy]
            cx = self._cx
            # If overwriting either half of a wide char, clean its partner
            old_w = row[cx][2]
            if old_w == 2 and cx + 1 < cols:
                row[cx + 1] = BLANK_CELL
            elif old_w == 0 and cx > 0:
                row[cx - 1] = BLANK_CELL
            row[cx] = (ch, style, 1)
            self._last_char = ch
            if cx + 1 >= cols:
                if auto_wrap:
                    self._pending_wrap = True
            else:
                self._cx = cx + 1

    def _put_char(self, ch: str, width: int) -> None:
        grid = self._grid
        cols = self._cols
        if width == 0:
            # Combining mark: append to previous cell if possible
            target_x = self._cx if self._pending_wrap else (self._cx - 1)
            if 0 <= target_x < cols:
                row = grid[self._cy]
                if row[target_x][2] == 0 and target_x > 0:
                    target_x -= 1
                prev_ch, prev_st, prev_w = row[target_x]
                if len(prev_ch) < 16:
                    row[target_x] = (prev_ch + ch, prev_st, prev_w)
            return

        if width == 2 and cols < 2:
            width = 1

        if self._pending_wrap:
            if self._auto_wrap:
                self._cx = 0
                self._linefeed()
            self._pending_wrap = False

        if width == 2 and self._cx == cols - 1:
            if self._auto_wrap:
                # Pad remaining single column and wrap to next line
                grid[self._cy][self._cx] = BLANK_CELL
                self._cx = 0
                self._linefeed()
            else:
                return

        row = grid[self._cy]
        cx = self._cx
        # Clean overlapped wide chars
        if row[cx][2] == 0 and cx > 0:
            row[cx - 1] = BLANK_CELL
        if row[cx][2] == 2 and cx + 1 < cols:
            row[cx + 1] = BLANK_CELL
        if width == 2 and cx + 1 < cols:
            if row[cx + 1][2] == 2 and cx + 2 < cols:
                row[cx + 2] = BLANK_CELL
            row[cx] = (ch, self._style, 2)
            row[cx + 1] = ("", self._style, 0)
            self._last_char = ch
            if cx + 2 >= cols:
                if self._auto_wrap:
                    self._pending_wrap = True
                self._cx = cols - 1
            else:
                self._cx = cx + 2
        else:
            row[cx] = (ch, self._style, 1)
            self._last_char = ch
            if cx + 1 >= cols:
                if self._auto_wrap:
                    self._pending_wrap = True
            else:
                self._cx = cx + 1

    # ------------------------------------------------------------------ C0 & ESC

    def _handle_c0(self, b: int) -> None:
        if b == 0x0D:  # CR
            self._cx = 0
            self._pending_wrap = False
        elif b in (0x0A, 0x0B, 0x0C):  # LF, VT, FF
            self._pending_wrap = False
            self._linefeed()
        elif b == 0x08:  # BS
            self._pending_wrap = False
            if self._cx > 0:
                self._cx -= 1
        elif b == 0x09:  # HT
            self._pending_wrap = False
            nxt = ((self._cx // 8) + 1) * 8
            self._cx = min(self._cols - 1, nxt)
        elif b == 0x07:  # BEL
            pass

    def _linefeed(self) -> None:
        if self._cy == self._scroll_bottom:
            self._scroll_up(1)
        elif self._cy < self._rows - 1:
            self._cy += 1

    def _reverse_index(self) -> None:
        self._pending_wrap = False
        if self._cy == self._scroll_top:
            self._scroll_down(1)
        elif self._cy > 0:
            self._cy -= 1

    def _scroll_up(self, count: int = 1) -> None:
        n = max(1, min(self._scroll_bottom - self._scroll_top + 1, int(count)))
        grid = self._grid
        top = self._scroll_top
        bot = self._scroll_bottom
        blank = self._blank_cell()
        push_sb = (
            not self._in_alt
            and self._max_scrollback > 0
            and top == 0
            and bot == self._rows - 1
        )
        if push_sb:
            for i in range(n):
                self._scrollback.append(grid[top + i])
        del grid[top : top + n]
        for _ in range(n):
            grid.insert(bot - n + 1, [blank] * self._cols)

    def _scroll_down(self, count: int = 1) -> None:
        n = max(1, min(self._scroll_bottom - self._scroll_top + 1, int(count)))
        grid = self._grid
        top = self._scroll_top
        bot = self._scroll_bottom
        blank = self._blank_cell()
        del grid[bot - n + 1 : bot + 1]
        for _ in range(n):
            grid.insert(top, [blank] * self._cols)

    def _save_cursor(self) -> None:
        target = self._saved_alt if self._in_alt else self._saved_primary
        target.cx = self._cx
        target.cy = self._cy
        target.style = self._style
        target.origin_mode = self._origin_mode
        target.auto_wrap = self._auto_wrap
        target.pending_wrap = self._pending_wrap

    def _restore_cursor(self) -> None:
        src = self._saved_alt if self._in_alt else self._saved_primary
        self._cx = max(0, min(self._cols - 1, src.cx))
        self._cy = max(0, min(self._rows - 1, src.cy))
        self._style = src.style
        self._origin_mode = src.origin_mode
        self._auto_wrap = src.auto_wrap
        self._pending_wrap = src.pending_wrap

    def _handle_esc_byte(self, b: int) -> None:
        if b == 0x5B:  # '[' -> CSI
            self._csi_buf.clear()
            self._state = _ST_CSI
        elif b == 0x5D:  # ']' -> OSC
            self._osc_buf.clear()
            self._state = _ST_OSC
        elif b in (0x50, 0x5F, 0x5E, 0x58):  # P=DCS, _=APC, ^=PM, X=SOS
            self._str_len = 0
            self._state = _ST_STR
        elif 0x20 <= b <= 0x2F:  # intermediate bytes e.g. '(', ')', '*', '+', '#'
            self._state = _ST_ESC_INT
        elif b == 0x37:  # '7' DECSC
            self._save_cursor()
            self._state = _ST_GROUND
        elif b == 0x38:  # '8' DECRC
            self._restore_cursor()
            self._state = _ST_GROUND
        elif b == 0x44:  # 'D' IND
            self._pending_wrap = False
            self._linefeed()
            self._state = _ST_GROUND
        elif b == 0x45:  # 'E' NEL
            self._cx = 0
            self._pending_wrap = False
            self._linefeed()
            self._state = _ST_GROUND
        elif b == 0x4D:  # 'M' RI
            self._reverse_index()
            self._state = _ST_GROUND
        elif b == 0x63:  # 'c' RIS
            self.reset()
        elif b == 0x1B:
            self._state = _ST_ESC
        else:
            self._state = _ST_GROUND

    # ------------------------------------------------------------------ CSI

    def _enqueue_reply(self, data: bytes) -> None:
        if data:
            self._device_replies.append(data)

    def _dispatch_csi(self, raw_params: bytes, final: str) -> None:
        text = raw_params.decode("ascii", errors="ignore")
        prefix = ""
        if text and text[0] in ("?", ">", "<", "=", "!"):
            prefix = text[0]
            text = text[1:]
        inter = ""
        while text and text[-1] in ("$", " ", '"', "'", "*"):
            inter = text[-1] + inter
            text = text[:-1]

        # Kitty keyboard protocol: CSI > flags u | CSI < count u | CSI = flags;mode u | CSI ? u
        if final == "u" and prefix in (">", "<", "=", "?") and not inter:
            self._handle_kitty_keyboard(prefix, text)
            return

        # DECRQM: CSI ? Ps $ p
        if final == "p" and prefix == "?" and inter == "$":
            self._handle_decrqm(text)
            return

        # Device Attributes: DA1 (CSI c / CSI 0 c) and DA2 (CSI > c / CSI > 0 c)
        if final == "c" and not inter:
            p0 = self._parse_int(text, 0)
            if prefix == "" and p0 == 0:
                self._enqueue_reply(b"\x1b[?62;22c")
            elif prefix == ">" and p0 == 0:
                self._enqueue_reply(b"\x1b[>0;10;0c")
            return

        # Device Status Report: DSR 5 / DSR 6 (CPR)
        if final == "n" and prefix == "" and not inter:
            p0 = self._parse_int(text, 0)
            if p0 == 5:
                self._enqueue_reply(b"\x1b[0n")
            elif p0 == 6:
                rep_y = (self._cy - self._scroll_top + 1) if self._origin_mode else (self._cy + 1)
                rep_x = self._cx + 1
                self._enqueue_reply(f"\x1b[{rep_y};{rep_x}R".encode("ascii"))
            return

        # DEC Private Modes: CSI ? Ps ; ... h / l
        if prefix == "?" and not inter and final in ("h", "l"):
            enable = final == "h"
            for part in text.split(";"):
                if part.isdigit():
                    self._set_dec_private_mode(int(part), enable)
            return

        if prefix or inter:
            return

        # SGR (supports both ';' and ':' subparameters)
        if final == "m":
            self._handle_sgr(text)
            return

        parts = text.split(";") if text else []

        def p(idx: int, default: int = 1) -> int:
            if idx < len(parts) and parts[idx].isdigit():
                v = int(parts[idx])
                return default if v == 0 else v
            return default

        def p_zero(idx: int, default: int = 0) -> int:
            if idx < len(parts) and parts[idx].isdigit():
                return int(parts[idx])
            return default

        if final == "A":  # CUU
            self._pending_wrap = False
            n = p(0, 1)
            limit = self._scroll_top if self._cy >= self._scroll_top else 0
            self._cy = max(limit, self._cy - n)
        elif final == "B":  # CUD
            self._pending_wrap = False
            n = p(0, 1)
            limit = self._scroll_bottom if self._cy <= self._scroll_bottom else (self._rows - 1)
            self._cy = min(limit, self._cy + n)
        elif final == "C":  # CUF
            self._pending_wrap = False
            self._cx = min(self._cols - 1, self._cx + p(0, 1))
        elif final == "D":  # CUB
            self._pending_wrap = False
            self._cx = max(0, self._cx - p(0, 1))
        elif final == "E":  # CNL
            self._pending_wrap = False
            self._cx = 0
            self._cy = min(self._rows - 1, self._cy + p(0, 1))
        elif final == "F":  # CPL
            self._pending_wrap = False
            self._cx = 0
            self._cy = max(0, self._cy - p(0, 1))
        elif final == "G":  # CHA
            self._pending_wrap = False
            self._cx = max(0, min(self._cols - 1, p(0, 1) - 1))
        elif final == "d":  # VPA
            self._pending_wrap = False
            row_idx = p(0, 1) - 1
            if self._origin_mode:
                self._cy = max(self._scroll_top, min(self._scroll_bottom, self._scroll_top + row_idx))
            else:
                self._cy = max(0, min(self._rows - 1, row_idx))
        elif final in ("H", "f"):  # CUP / HVP
            self._pending_wrap = False
            row_idx = p(0, 1) - 1
            col_idx = p(1, 1) - 1
            if self._origin_mode:
                self._cy = max(self._scroll_top, min(self._scroll_bottom, self._scroll_top + row_idx))
            else:
                self._cy = max(0, min(self._rows - 1, row_idx))
            self._cx = max(0, min(self._cols - 1, col_idx))
        elif final == "J":  # ED
            self._erase_display(p_zero(0, 0))
        elif final == "K":  # EL
            self._erase_line(p_zero(0, 0))
        elif final == "L":  # IL
            if self._scroll_top <= self._cy <= self._scroll_bottom:
                self._pending_wrap = False
                n = min(p(0, 1), self._scroll_bottom - self._cy + 1)
                grid = self._grid
                blank = self._blank_cell()
                del grid[self._scroll_bottom - n + 1 : self._scroll_bottom + 1]
                for _ in range(n):
                    grid.insert(self._cy, [blank] * self._cols)
        elif final == "M":  # DL
            if self._scroll_top <= self._cy <= self._scroll_bottom:
                self._pending_wrap = False
                n = min(p(0, 1), self._scroll_bottom - self._cy + 1)
                grid = self._grid
                blank = self._blank_cell()
                del grid[self._cy : self._cy + n]
                for _ in range(n):
                    grid.insert(self._scroll_bottom - n + 1, [blank] * self._cols)
        elif final == "P":  # DCH
            self._pending_wrap = False
            n = min(p(0, 1), self._cols - self._cx)
            row = self._grid[self._cy]
            blank = self._blank_cell()
            self._clean_wide_span_boundaries(row, self._cx, self._cx + n, blank)
            del row[self._cx : self._cx + n]
            row.extend([blank] * n)
        elif final == "@":  # ICH
            self._pending_wrap = False
            n = min(p(0, 1), self._cols - self._cx)
            row = self._grid[self._cy]
            blank = self._blank_cell()
            if n > 0 and 0 < self._cx < self._cols and row[self._cx][2] == 0:
                row[self._cx - 1] = blank
                row[self._cx] = blank
            row[self._cx : self._cx] = [blank] * n
            del row[self._cols :]
            if self._cols > 0 and row[self._cols - 1][2] == 2:
                row[self._cols - 1] = blank
        elif final == "X":  # ECH
            self._pending_wrap = False
            n = min(p(0, 1), self._cols - self._cx)
            row = self._grid[self._cy]
            blank = self._blank_cell()
            end = self._cx + n
            self._clean_wide_span_boundaries(row, self._cx, end, blank)
            for x in range(self._cx, end):
                row[x] = blank
        elif final == "S":  # SU
            self._scroll_up(p(0, 1))
        elif final == "T":  # SD
            self._scroll_down(p(0, 1))
        elif final == "r":  # DECSTBM
            top = p(0, 1) - 1
            bot = p(1, self._rows) - 1
            top = max(0, min(self._rows - 1, top))
            bot = max(0, min(self._rows - 1, bot))
            if top < bot:
                self._scroll_top = top
                self._scroll_bottom = bot
            else:
                self._scroll_top = 0
                self._scroll_bottom = self._rows - 1
            self._cx = 0
            self._cy = self._scroll_top if self._origin_mode else 0
            self._pending_wrap = False
        elif final == "s":  # SCP
            self._save_cursor()
        elif final == "u":  # RCP
            self._restore_cursor()
        elif final == "b":  # REP
            if self._last_char:
                w = _char_cell_width(self._last_char)
                if w > 0:
                    # Cap strictly to remaining cells on the current line (<= cols)
                    # to eliminate 9-byte CSI REP CPU-amplification DoS.
                    rem = max(0, self._cols - self._cx) if not self._pending_wrap else 0
                    max_reps = min(self._cols, rem // w)
                    n = min(p(0, 1), max_reps)
                    if n > 0:
                        if w == 1:
                            row = self._grid[self._cy]
                            cx = self._cx
                            end = cx + n
                            blank = self._blank_cell()
                            self._clean_wide_span_boundaries(row, cx, end, blank)
                            cell = (self._last_char, self._style, 1)
                            row[cx:end] = [cell] * n
                            if end >= self._cols:
                                self._cx = self._cols - 1
                                if self._auto_wrap:
                                    self._pending_wrap = True
                            else:
                                self._cx = end
                        else:
                            for _ in range(n):
                                self._put_char(self._last_char, w)

    @staticmethod
    def _parse_int(text: str, default: int = 0) -> int:
        s = text.split(";", 1)[0].strip()
        return int(s) if s.isdigit() else default

    def _erase_display(self, mode: int) -> None:
        grid = self._grid
        blank = self._blank_cell()
        if mode == 0:
            self._erase_line(0)
            for y in range(self._cy + 1, self._rows):
                grid[y] = [blank] * self._cols
        elif mode == 1:
            for y in range(0, self._cy):
                grid[y] = [blank] * self._cols
            self._erase_line(1)
        elif mode == 2:
            for y in range(self._rows):
                grid[y] = [blank] * self._cols
        elif mode == 3:
            if not self._in_alt:
                self._scrollback.clear()

    @staticmethod
    def _clean_wide_span_boundaries(
        row: list[Cell], start: int, end: int, blank: Cell
    ) -> None:
        """Clear orphaned wide-char halves (w==2 / w==0) on affected [start, end) boundaries."""
        cols = len(row)
        if start >= end or cols <= 0:
            return
        if 0 < start < cols and (row[start][2] == 0 or row[start - 1][2] == 2):
            row[start - 1] = blank
        if 0 < end < cols and (row[end][2] == 0 or row[end - 1][2] == 2):
            row[end] = blank

    def _erase_line(self, mode: int) -> None:
        row = self._grid[self._cy]
        blank = self._blank_cell()
        if mode == 0:
            self._clean_wide_span_boundaries(row, self._cx, self._cols, blank)
            for x in range(self._cx, self._cols):
                row[x] = blank
        elif mode == 1:
            end = min(self._cx + 1, self._cols)
            self._clean_wide_span_boundaries(row, 0, end, blank)
            for x in range(0, end):
                row[x] = blank
        elif mode == 2:
            self._grid[self._cy] = [blank] * self._cols

    def _set_dec_private_mode(self, mode: int, enable: bool) -> None:
        if mode == 1:
            self._app_cursor_keys = enable
        elif mode == 6:
            self._origin_mode = enable
            self._cx = 0
            self._cy = self._scroll_top if enable else 0
            self._pending_wrap = False
        elif mode == 7:
            self._auto_wrap = enable
        elif mode == 25:
            self._cursor_visible = enable
        elif mode in (47, 1047, 1049):
            self._switch_alt_screen(mode, enable)
        elif mode in (1000, 1002, 1003):
            if enable:
                self._mouse_mode = mode
            elif self._mouse_mode == mode:
                self._mouse_mode = 0
        elif mode == 1004:
            self._focus_reporting = enable
        elif mode == 1006:
            self._mouse_sgr = enable
        elif mode == 2004:
            self._bracketed_paste = enable
        elif mode == 2026:
            self._mode_2026 = enable
        elif mode == 2027:
            self._mode_2027 = enable

    def _switch_alt_screen(self, mode: int, enable: bool) -> None:
        if enable:
            if not self._in_alt:
                if mode == 1049:
                    self._alt_saved_primary_cursor = _SavedCursor(
                        cx=self._cx,
                        cy=self._cy,
                        style=self._style,
                        origin_mode=self._origin_mode,
                        auto_wrap=self._auto_wrap,
                        pending_wrap=self._pending_wrap,
                    )
                self._saved_primary_scroll = (self._scroll_top, self._scroll_bottom)
                self._in_alt = True
                if mode in (1047, 1049):
                    self._alt = self._make_grid(self._cols, self._rows)
                self._scroll_top = 0
                self._scroll_bottom = self._rows - 1
                if mode == 1049:
                    self._cx = 0
                    self._cy = 0
                    self._pending_wrap = False
        else:
            if self._in_alt:
                if mode == 1047:
                    self._alt = self._make_grid(self._cols, self._rows)
                self._in_alt = False
                top, bot = self._saved_primary_scroll
                self._scroll_top = max(0, min(self._rows - 1, top))
                self._scroll_bottom = max(self._scroll_top, min(self._rows - 1, bot))
                if mode == 1049:
                    s = self._alt_saved_primary_cursor
                    self._cx = max(0, min(self._cols - 1, s.cx))
                    self._cy = max(0, min(self._rows - 1, s.cy))
                    self._style = s.style
                    self._origin_mode = s.origin_mode
                    self._auto_wrap = s.auto_wrap
                    self._pending_wrap = s.pending_wrap

    def _handle_decrqm(self, text: str) -> None:
        if not text.isdigit():
            return
        ps = int(text)
        known: dict[int, bool] = {
            1: self._app_cursor_keys,
            6: self._origin_mode,
            7: self._auto_wrap,
            25: self._cursor_visible,
            47: self._in_alt,
            1000: self._mouse_mode == 1000,
            1002: self._mouse_mode == 1002,
            1003: self._mouse_mode == 1003,
            1004: self._focus_reporting,
            1006: self._mouse_sgr,
            1047: self._in_alt,
            1049: self._in_alt,
            2004: self._bracketed_paste,
            2026: self._mode_2026,
            2027: self._mode_2027,
        }
        if ps in known:
            pm = 1 if known[ps] else 2
        else:
            pm = 0
        self._enqueue_reply(f"\x1b[?{ps};{pm}$y".encode("ascii"))

    def _handle_kitty_keyboard(self, prefix: str, text: str) -> None:
        stack = self._kitty_stack
        if prefix == "?":
            self._enqueue_reply(f"\x1b[?{self.kitty_kb_flags}u".encode("ascii"))
            return
        if prefix == ">":
            flags = self._parse_int(text, 0) & 0x1F
            if len(stack) >= MAX_KITTY_STACK_DEPTH:
                del stack[0]
            stack.append(flags)
            return
        if prefix == "<":
            count = self._parse_int(text, 1)
            if count <= 0:
                count = 1
            for _ in range(min(count, len(stack))):
                stack.pop()
            return
        if prefix == "=":
            parts = text.split(";") if text else []
            flags = int(parts[0]) & 0x1F if parts and parts[0].isdigit() else 0
            mode = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 1
            cur = stack[-1] if stack else 0
            if mode == 2:
                new_val = (cur | flags) & 0x1F
            elif mode == 3:
                new_val = (cur & ~flags) & 0x1F
            else:
                new_val = flags
            if stack:
                stack[-1] = new_val
            else:
                stack.append(new_val)

    def _handle_sgr(self, text: str) -> None:
        if not text:
            self._style = DEFAULT_STYLE
            return
        flags, fg, bg = self._style
        tokens = text.split(";")
        idx = 0
        ntok = len(tokens)
        while idx < ntok:
            tok = tokens[idx]
            idx += 1
            if not tok:
                flags, fg, bg = DEFAULT_STYLE
                continue

            # Handle colon subparameters e.g. 38:5:196 or 38:2::255:128:0 or 4:3
            if ":" in tok:
                sub = [int(x) if x.isdigit() else 0 for x in tok.split(":")]
                code = sub[0]
                if code in (38, 48) and len(sub) >= 2:
                    color: ColorVal = None
                    if sub[1] == 5 and len(sub) >= 3:
                        color = max(0, min(255, sub[2]))
                    elif sub[1] == 2:
                        # 38:2:cs:r:g:b (6 parts) or 38:2:r:g:b (5 parts)
                        if len(sub) >= 6:
                            color = (
                                max(0, min(255, sub[3])),
                                max(0, min(255, sub[4])),
                                max(0, min(255, sub[5])),
                            )
                        elif len(sub) >= 5:
                            color = (
                                max(0, min(255, sub[2])),
                                max(0, min(255, sub[3])),
                                max(0, min(255, sub[4])),
                            )
                    if color is not None:
                        if code == 38:
                            fg = color
                        else:
                            bg = color
                elif code == 4:
                    if len(sub) > 1 and sub[1] == 0:
                        flags &= ~SGR_UNDERLINE
                    else:
                        flags |= SGR_UNDERLINE
                continue

            if not tok.isdigit():
                continue
            code = int(tok)
            if code == 0:
                flags, fg, bg = DEFAULT_STYLE
            elif code == 1:
                flags |= SGR_BOLD
            elif code == 2:
                flags |= SGR_DIM
            elif code == 3:
                flags |= SGR_ITALIC
            elif code == 4:
                flags |= SGR_UNDERLINE
            elif code in (5, 6):
                flags |= SGR_BLINK
            elif code == 7:
                flags |= SGR_INVERSE
            elif code == 8:
                flags |= SGR_HIDDEN
            elif code == 9:
                flags |= SGR_STRIKE
            elif code in (21, 22):
                flags &= ~(SGR_BOLD | SGR_DIM)
            elif code == 23:
                flags &= ~SGR_ITALIC
            elif code == 24:
                flags &= ~SGR_UNDERLINE
            elif code == 25:
                flags &= ~SGR_BLINK
            elif code == 27:
                flags &= ~SGR_INVERSE
            elif code == 28:
                flags &= ~SGR_HIDDEN
            elif code == 29:
                flags &= ~SGR_STRIKE
            elif 30 <= code <= 37:
                fg = code - 30
            elif code == 39:
                fg = None
            elif 40 <= code <= 47:
                bg = code - 40
            elif code == 49:
                bg = None
            elif 90 <= code <= 97:
                fg = (code - 90) + 8
            elif 100 <= code <= 107:
                bg = (code - 100) + 8
            elif code in (38, 48):
                if idx < ntok and tokens[idx].isdigit():
                    kind = int(tokens[idx])
                    if kind == 5 and idx + 1 < ntok and tokens[idx + 1].isdigit():
                        val = max(0, min(255, int(tokens[idx + 1])))
                        idx += 2
                        if code == 38:
                            fg = val
                        else:
                            bg = val
                    elif kind == 2 and idx + 3 < ntok:
                        r_s, g_s, b_s = tokens[idx + 1], tokens[idx + 2], tokens[idx + 3]
                        if r_s.isdigit() and g_s.isdigit() and b_s.isdigit():
                            rgb = (
                                max(0, min(255, int(r_s))),
                                max(0, min(255, int(g_s))),
                                max(0, min(255, int(b_s))),
                            )
                            idx += 4
                            if code == 38:
                                fg = rgb
                            else:
                                bg = rgb

        self._style = (flags, fg, bg)

    # ------------------------------------------------------------------ OSC

    def _dispatch_osc(self, raw_body: bytes) -> None:
        if not raw_body:
            return
        try:
            body = raw_body.decode("utf-8", errors="replace")
        except Exception:  # noqa: BLE001
            return
        if ";" not in body:
            return
        code, rest = body.split(";", 1)
        if code in ("0", "2"):
            self._title = sanitize_text(rest, single_line=True, max_bytes=512)

    # ------------------------------------------------------------------ Snapshot serialization

    def _emit_modes_and_cursor(self, out: list[str]) -> None:
        # Scroll region (DECSTBM) - note DECSTBM homes cursor, so always emit BEFORE CUP!
        if (self._scroll_top, self._scroll_bottom) != (0, self._rows - 1):
            out.append(f"\x1b[{self._scroll_top + 1};{self._scroll_bottom + 1}r")
        else:
            out.append("\x1b[r")

        # DEC private modes
        out.append("\x1b[?6h" if self._origin_mode else "\x1b[?6l")
        out.append("\x1b[?7h" if self._auto_wrap else "\x1b[?7l")
        out.append("\x1b[?1h" if self._app_cursor_keys else "\x1b[?1l")
        out.append("\x1b[?2004h" if self._bracketed_paste else "\x1b[?2004l")
        out.append("\x1b[?1004h" if self._focus_reporting else "\x1b[?1004l")
        out.append("\x1b[?2027h" if self._mode_2027 else "\x1b[?2027l")

        # Mouse tracking modes: emit disabled 'l' modes BEFORE the active 'h' mode
        # so terminals sharing one mouse-mode slot (e.g. xterm.js) don't clear it.
        for m in (1000, 1002, 1003):
            if self._mouse_mode != m:
                out.append(f"\x1b[?{m}l")
        if self._mouse_mode in (1000, 1002, 1003):
            out.append(f"\x1b[?{self._mouse_mode}h")
        out.append("\x1b[?1006h" if self._mouse_sgr else "\x1b[?1006l")

        # Kitty keyboard stack for active screen: ALWAYS clear client stack first
        # (even when empty) so clients are never stranded in Kitty CSI u mode.
        out.append(f"\x1b[<{MAX_KITTY_STACK_DEPTH}u")
        for flags in self._kitty_stack:
            out.append(f"\x1b[>{flags}u")

        # Window title
        if self._title:
            out.append(f"\x1b]2;{self._title}\x07")

        # Active SGR pen state
        if self._style != DEFAULT_STYLE:
            out.append(_emit_sgr_transition(DEFAULT_STYLE, self._style))
        else:
            out.append("\x1b[0m")

        # Exact cursor position (1-indexed; relative to scroll_top if origin_mode enabled)
        cup_row = (self._cy - self._scroll_top + 1) if self._origin_mode else (self._cy + 1)
        cup_row = max(1, cup_row)
        cup_col = max(1, self._cx + 1)
        out.append(f"\x1b[{cup_row};{cup_col}H")

        # Cursor visibility (DECTCEM ?25)
        out.append("\x1b[?25h" if self._cursor_visible else "\x1b[?25l")

    def serialize_vt_snapshot(self, *, include_scrollback: bool = True) -> bytes:
        """Emit an atomic Mode-2026-wrapped VT rehydration sequence.

        When *include_scrollback* is True, clears client scrollback (``CSI 3 J``)
        and replays scrollback + primary screen (+ alt screen if active) so a fresh
        emulator converges to the exact screen, scrollback, modes, and cursor.
        When *include_scrollback* is False (viewport-only recovery), preserves the
        client's existing scrollback buffer (no ``CSI 3 J``).
        """
        out: list[str] = []
        # Atomic Mode 2026 begin + hide cursor during repaint + reset pen/region/origin
        out.append("\x1b[?2026h\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?7l")

        if include_scrollback:
            # Start cleanly on primary screen and wipe stale scrollback
            out.append("\x1b[?1049l\x1b[2J\x1b[3J\x1b[H")
            # Emit scrollback + primary rows separated by \r\n so scrollback lines scroll off top
            all_primary_rows: list[list[Cell]] = list(self._scrollback) + list(self._primary)
            last_idx = len(all_primary_rows) - 1
            for idx, row in enumerate(all_primary_rows):
                line = _serialize_row(row)
                if line:
                    out.append(line)
                if idx < last_idx:
                    out.append("\r\n")
            if self._in_alt:
                # Restore primary saved cursor/pen/wrap before entering alt screen
                s = self._alt_saved_primary_cursor
                if s.style != DEFAULT_STYLE:
                    out.append(_emit_sgr_transition(DEFAULT_STYLE, s.style))
                if s.auto_wrap:
                    out.append("\x1b[?7h")
                out.append(f"\x1b[{s.cy + 1};{s.cx + 1}H")
                out.append("\x1b[?1049h\x1b[0m\x1b[?7l\x1b[2J\x1b[H")
                for y, row in enumerate(self._alt):
                    line = _serialize_row(row)
                    if line:
                        out.append(f"\x1b[{y + 1};1H{line}")
        else:
            # Viewport-only recovery: never clear scrollback (no CSI 3 J!)
            if self._in_alt:
                # Paint primary viewport + saved primary cursor BEFORE entering alt-screen
                # so refreshing/recovering inside vim/less restores BOTH primary scrollback
                # AND primary viewport/cursor when exiting alt-screen (?1049l).
                out.append("\x1b[?1049l\x1b[2J\x1b[H")
                for y, row in enumerate(self._primary):
                    line = _serialize_row(row)
                    if line:
                        out.append(f"\x1b[{y + 1};1H{line}")
                s = self._alt_saved_primary_cursor
                if s.style != DEFAULT_STYLE:
                    out.append(_emit_sgr_transition(DEFAULT_STYLE, s.style))
                if s.auto_wrap:
                    out.append("\x1b[?7h")
                out.append(f"\x1b[{s.cy + 1};{s.cx + 1}H")
                out.append("\x1b[?1049h\x1b[0m\x1b[?7l\x1b[2J\x1b[H")
                for y, row in enumerate(self._alt):
                    line = _serialize_row(row)
                    if line:
                        out.append(f"\x1b[{y + 1};1H{line}")
            else:
                out.append("\x1b[?1049l\x1b[2J\x1b[H")
                for y, row in enumerate(self._primary):
                    line = _serialize_row(row)
                    if line:
                        out.append(f"\x1b[{y + 1};1H{line}")

        self._emit_modes_and_cursor(out)
        # End atomic Mode 2026 frame
        out.append("\x1b[?2026l")
        return "".join(out).encode("utf-8")

    def serialize_viewport_and_scrollback(
        self, *, max_scrollback_bytes: int = 4 * 1024 * 1024
    ) -> tuple[bytes, bytes]:
        """Return ``(viewport_bytes, scrollback_bytes)`` for wire TERM_SNAPSHOT framing.

        ``viewport_bytes`` is a self-contained atomic Mode-2026 repaint (without ``CSI 3 J``)
        so clients can apply ``scrollback_bytes`` before ``viewport_bytes`` OR paint
        ``viewport_bytes`` immediately for viewport-first hydration.
        """
        viewport_b = self.serialize_vt_snapshot(include_scrollback=False)
        if not self._scrollback or max_scrollback_bytes <= 0:
            return viewport_b, b""

        sb_chunks: list[bytes] = []
        total = 0
        cap = int(max_scrollback_bytes)
        for row in reversed(self._scrollback):
            line_b = (_serialize_row(row) + "\r\n").encode("utf-8")
            if total + len(line_b) > cap:
                break
            sb_chunks.append(line_b)
            total += len(line_b)
        sb_chunks.reverse()
        return viewport_b, b"".join(sb_chunks)

    def hydrate_from_snapshot(
        self,
        *,
        cols: int,
        rows: int,
        viewport: bytes,
        scrollback: bytes = b"",
        mode_bits: int | None = None,
        cx: int | None = None,
        cy: int | None = None,
    ) -> None:
        """Restore exact scrollback, viewport, modes, and cursor from a GHOSTSNP payload.

        Correctly handles 0, ``< rows``, ``== rows``, and ``> rows`` scrollback lines
        as well as active alt-screen, without losing trailing scrollback rows to ED2.
        """
        c = max(2, int(cols))
        r = max(1, int(rows))
        self.reset()
        self._scrollback.clear()
        self._title = ""
        self.resize(c, r)
        if scrollback:
            self.feed(b"\x1b[?25l\x1b[0m\x1b[r\x1b[?6l\x1b[?7l\x1b[?1049l\x1b[2J\x1b[3J\x1b[H")
            self.feed(scrollback)
            needs_crlf = scrollback[-1] != 0x0A
            push_count = max(0, self._rows - 1) + (1 if needs_crlf else 0)
            if push_count > 0:
                self.feed(b"\x1b[0m" + (b"\r\n" * push_count))
        if viewport:
            self.feed(viewport)
        else:
            self._auto_wrap = True
            self._cursor_visible = True
            if cx is not None and cy is not None:
                self._cx = max(0, min(self._cols - 1, int(cx)))
                self._cy = max(0, min(self._rows - 1, int(cy)))
            if mode_bits is not None:
                self._cursor_visible = bool(mode_bits & MODE_CURSOR_VISIBLE)
        # Never emit stale device replies generated during synthetic hydration
        self.pending_device_replies(consume=True)


# ===================================================================== Optional libghostty-vt loader


_LIBGHOSTTY_PROBE_DONE = False
_LIBGHOSTTY_PROBE_PATH: str | None = None


def find_libghostty_vt(*, force_refresh: bool = False) -> str | None:
    """Locate ``libghostty-vt`` shared library on the host via fast zero-fork ``dlopen``.

    Never calls ``ctypes.util.find_library()`` (which forks ``ldconfig``/``gcc``
    subprocesses) so ``PtyDaemon``'s selector loop remains strictly non-blocking.
    """
    global _LIBGHOSTTY_PROBE_DONE, _LIBGHOSTTY_PROBE_PATH
    env_path = os.environ.get("KORE_LIBGHOSTTY_VT_PATH", "").strip()
    if env_path:
        return env_path if os.path.isfile(env_path) else None
    if _LIBGHOSTTY_PROBE_DONE and not force_refresh:
        return _LIBGHOSTTY_PROBE_PATH

    found: str | None = None
    for cand in (
        "libghostty-vt.so.1",
        "libghostty-vt.so",
        "libghostty-vt.dylib",
        "/usr/local/lib/libghostty-vt.so.1",
        "/usr/lib/libghostty-vt.so.1",
    ):
        if os.path.isabs(cand):
            if os.path.isfile(cand):
                found = cand
                break
        else:
            try:
                ctypes.CDLL(cand)
                found = cand
                break
            except OSError:
                continue
    _LIBGHOSTTY_PROBE_DONE = True
    _LIBGHOSTTY_PROBE_PATH = found
    return found


class GhosttyVtEngine(VtEngine):
    """Optional ctypes-accelerated ``libghostty-vt`` engine with stdlib mirror.

    Automatically binds ``libghostty-vt.so.1`` when present on the host. If the
    shared library is absent or missing expected C-ABI symbols, raises
    ``RuntimeError`` on direct construction so ``create_vt_engine()`` can fall
    back seamlessly to ``StdlibVtEngine``.
    """

    _REQUIRED_SYMBOLS = (
        "ghostty_terminal_new",
        "ghostty_terminal_free",
        "ghostty_terminal_vt_write",
        "ghostty_terminal_resize",
    )

    @classmethod
    def is_available(cls) -> bool:
        path = find_libghostty_vt()
        if not path:
            return False
        try:
            lib = ctypes.CDLL(path)
            return all(hasattr(lib, sym) for sym in cls._REQUIRED_SYMBOLS)
        except OSError:
            return False

    def __init__(
        self,
        cols: int = 120,
        rows: int = 36,
        *,
        max_scrollback: int = DEFAULT_MAX_SCROLLBACK,
        lib_path: str | None = None,
    ) -> None:
        path = lib_path or find_libghostty_vt()
        if not path:
            raise RuntimeError("libghostty-vt shared library not found on host")
        try:
            lib = ctypes.CDLL(path)
        except OSError as exc:
            raise RuntimeError(f"failed to load libghostty-vt from {path!r}: {exc}") from exc
        missing = [s for s in self._REQUIRED_SYMBOLS if not hasattr(lib, s)]
        if missing:
            raise RuntimeError(f"libghostty-vt missing required C-ABI symbols: {missing}")

        self._lib: Any = lib
        self._lib_path = path
        self._handle: ctypes.c_void_p | None = None
        # Mirror stdlib state for uniform snapshot/query/cell semantics across ABI versions
        self._mirror = StdlibVtEngine(cols=cols, rows=rows, max_scrollback=max_scrollback)

        # Configure C-ABI prototypes
        self._lib.ghostty_terminal_new.argtypes = [ctypes.c_uint16, ctypes.c_uint16, ctypes.c_size_t]
        self._lib.ghostty_terminal_new.restype = ctypes.c_void_p
        self._lib.ghostty_terminal_free.argtypes = [ctypes.c_void_p]
        self._lib.ghostty_terminal_free.restype = None
        self._lib.ghostty_terminal_vt_write.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_size_t,
        ]
        self._lib.ghostty_terminal_vt_write.restype = None
        self._lib.ghostty_terminal_resize.argtypes = [
            ctypes.c_void_p,
            ctypes.c_uint16,
            ctypes.c_uint16,
        ]
        self._lib.ghostty_terminal_resize.restype = None

        handle = self._lib.ghostty_terminal_new(
            self._mirror.cols, self._mirror.rows, max_scrollback
        )
        if not handle:
            raise RuntimeError("ghostty_terminal_new returned NULL")
        self._handle = ctypes.c_void_p(handle)

    def close(self) -> None:
        h = self._handle
        if h is not None:
            self._handle = None
            try:
                self._lib.ghostty_terminal_free(h)
            except Exception:  # noqa: BLE001
                pass

    def __del__(self) -> None:
        self.close()

    @property
    def backend_name(self) -> str:
        return "libghostty-vt"

    @property
    def cols(self) -> int:
        return self._mirror.cols

    @property
    def rows(self) -> int:
        return self._mirror.rows

    @property
    def cursor(self) -> tuple[int, int]:
        return self._mirror.cursor

    @property
    def in_alt_screen(self) -> bool:
        return self._mirror.in_alt_screen

    @property
    def cursor_visible(self) -> bool:
        return self._mirror.cursor_visible

    @property
    def bracketed_paste(self) -> bool:
        return self._mirror.bracketed_paste

    @property
    def mouse_mode(self) -> int:
        return self._mirror.mouse_mode

    @property
    def mouse_sgr(self) -> bool:
        return self._mirror.mouse_sgr

    @property
    def focus_reporting(self) -> bool:
        return self._mirror.focus_reporting

    @property
    def mode_2026(self) -> bool:
        return self._mirror.mode_2026

    @property
    def mode_2027(self) -> bool:
        return self._mirror.mode_2027

    @property
    def kitty_kb_flags(self) -> int:
        return self._mirror.kitty_kb_flags

    @property
    def title(self) -> str:
        return self._mirror.title

    @property
    def scroll_region(self) -> tuple[int, int]:
        return self._mirror.scroll_region

    def feed(self, data: bytes) -> None:
        if not data:
            return
        if self._handle is not None:
            buf = ctypes.create_string_buffer(data, len(data))
            self._lib.ghostty_terminal_vt_write(self._handle, ctypes.cast(buf, ctypes.c_void_p), len(data))
        self._mirror.feed(data)

    def resize(self, cols: int, rows: int) -> None:
        self._mirror.resize(cols, rows)
        if self._handle is not None:
            self._lib.ghostty_terminal_resize(self._handle, self._mirror.cols, self._mirror.rows)

    def is_ground_state(self) -> bool:
        return self._mirror.is_ground_state()

    def pending_device_replies(self, *, consume: bool = True) -> list[bytes]:
        return self._mirror.pending_device_replies(consume=consume)

    def serialize_vt_snapshot(self, *, include_scrollback: bool = True) -> bytes:
        return self._mirror.serialize_vt_snapshot(include_scrollback=include_scrollback)

    def serialize_viewport_and_scrollback(
        self, *, max_scrollback_bytes: int = 4 * 1024 * 1024
    ) -> tuple[bytes, bytes]:
        return self._mirror.serialize_viewport_and_scrollback(
            max_scrollback_bytes=max_scrollback_bytes
        )

    def hydrate_from_snapshot(
        self,
        *,
        cols: int,
        rows: int,
        viewport: bytes,
        scrollback: bytes = b"",
        mode_bits: int | None = None,
        cx: int | None = None,
        cy: int | None = None,
    ) -> None:
        self._mirror.hydrate_from_snapshot(
            cols=cols,
            rows=rows,
            viewport=viewport,
            scrollback=scrollback,
            mode_bits=mode_bits,
            cx=cx,
            cy=cy,
        )
        if self._handle is not None:
            self._lib.ghostty_terminal_resize(self._handle, self._mirror.cols, self._mirror.rows)
            rehyd = self._mirror.serialize_vt_snapshot(include_scrollback=True)
            if rehyd:
                buf = ctypes.create_string_buffer(rehyd, len(rehyd))
                self._lib.ghostty_terminal_vt_write(self._handle, ctypes.cast(buf, ctypes.c_void_p), len(rehyd))

    def get_viewport_lines(self) -> list[str]:
        return self._mirror.get_viewport_lines()

    def get_scrollback_lines(self) -> list[str]:
        return self._mirror.get_scrollback_lines()

    def get_cell(self, x: int, y: int) -> Cell:
        return self._mirror.get_cell(x, y)


def create_vt_engine(
    cols: int = 120,
    rows: int = 36,
    *,
    max_scrollback: int = DEFAULT_MAX_SCROLLBACK,
    prefer_ghostty: bool = True,
) -> VtEngine:
    """Instantiate a ``VtEngine`` (stdlib by default; opt-in via ``KORE_VT_BACKEND=ghostty``)."""
    if prefer_ghostty and os.environ.get("KORE_VT_BACKEND", "").strip().lower() == "ghostty":
        if GhosttyVtEngine.is_available():
            try:
                return GhosttyVtEngine(cols=cols, rows=rows, max_scrollback=max_scrollback)
            except RuntimeError:
                pass
    return StdlibVtEngine(cols=cols, rows=rows, max_scrollback=max_scrollback)
