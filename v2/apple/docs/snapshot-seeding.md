# Seeding a client VT engine from `TERM_VIEWPORT`

`KoreVTEngine.apply(_:)` rebuilds terminal state from a `ViewportSnapshot`
(`KORESNP1`, see `PROTOCOL_V2.md` §2.1 and §2.2). It replays the same steps as
kore-vt's `restore_snapshot`: reset, resize, scrollback ANSI followed by one
CRLF per screen row, `?1049h` when `ALT_SCREEN` is set, ED 2 and the viewport
ANSI, cursor position, then the modes listed below.

The snapshot carries less than a terminal's full state, so a seeded engine is
an approximation of the daemon's engine, not a copy.

## Restored

- Screen contents with per-cell SGR, the scrollback lines included in the
  snapshot, and the active screen (primary or alternate).
- Cursor position and visibility. Cursor shape is applied when
  `cursor.style` is 1 to 6, but the daemon currently always sends 0.
- `BRACKETED_PASTE`, `APP_CURSOR_KEYS`, `FOCUS_EVENTS`, `SYNC_OUTPUT`,
  `MOUSE_SGR` and `AUTO_WRAP`, exactly.
- `MOUSE_ANY` as normal tracking (mode 1000).
- `KITTY_KEYBOARD` as flag 1 (disambiguate) on the active screen. Only the
  Apple client does this; kore-vt's `restore_snapshot` does not restore kitty
  flags yet.
- Title and working directory.

## Not restored

The snapshot has no field for these, so the seeded engine falls back to the
power-on default until the program sets them again:

- Scroll region (DECSTBM) and left/right margins (DECSLRM).
- The current SGR pen: text written after the seed uses whatever SGR the
  viewport replay left active, not the program's pen.
- Origin mode (DECOM), insert mode (IRM) and keypad mode (DECKPAM).
- Button-event (1002) and any-event (1003) mouse tracking, which come back as
  1000; and the exact kitty keyboard flags and their push stack.
- The pending-wrap flag: a cursor parked past the last column wraps at the
  next character on the daemon but not on the client.
- Character sets (G0 to G3 designations, shift state).
- Tab stops, the saved cursor (DECSC), and OSC 4/10/11/12 color overrides.
- Primary screen contents while the alternate screen is active: only the
  active screen is sent, so leaving the alternate screen shows a blank
  primary.

The renderer will diverge from the daemon's engine when the program relies
on one of these after a seed, for example a pager that sets a scroll region
once and then scrolls with LF.

## Protocol follow-up

Proposed change to `ViewportSnapshot` so both engines can restore the gaps
above:

1. Add a `vt_state` object (optional, so old clients ignore it): scroll
   region top/bottom and left/right margins, current SGR as an SGR parameter
   string, origin, insert and keypad modes, pending-wrap, charset
   designations and shift state, tab stops, saved cursor, kitty keyboard
   flags for each screen, and the exact mouse tracking mode (`x10`,
   `normal`, `button` or `any`).
2. Alternatively, add a `restore_ansi` string that the daemon builds from its
   engine state and the client feeds after the viewport ANSI. This keeps
   restore logic in one place but cannot express pending-wrap.
3. Optionally send primary screen contents (`primary_ansi`) while the
   alternate screen is active.

Until one of these lands, `MOUSE_ANY` and `KITTY_KEYBOARD` stay lossy and the
items in "Not restored" are not carried by the protocol.
