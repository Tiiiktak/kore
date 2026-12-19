# Seeding a client VT engine from `TERM_VIEWPORT`

`KoreVTEngine.apply(_:)` rebuilds terminal state from a `ViewportSnapshot`
(`KORESNP1`, see `PROTOCOL_V2.md` §2.1 and §2.2). It replays the same steps as
kore-vt's `restore_snapshot`: reset, resize, scrollback ANSI followed by an
SGR reset and one CRLF per screen row, `?1049h` when `ALT_SCREEN` is set, an
SGR reset, ED 2 and the viewport ANSI (whenever the snapshot has scrollback or
viewport content), cursor position, then the modes listed below.

The snapshot carries less than a terminal's full state, so a seeded engine is
an approximation of the daemon's engine, not a copy.

## Restored

- Screen contents with per-cell SGR, the scrollback lines included in the
  snapshot, and the active screen (primary or alternate).
- Cursor position and visibility. Cursor shape is applied when
  `cursor.style` is 1 to 6, but the daemon currently always sends 0
  (`CursorState { style: 0 }` is hardcoded in `GhosttyVtEngine::cursor` in
  `crates/kore-vt/src/engine.rs`).
- `BRACKETED_PASTE`, `APP_CURSOR_KEYS`, `FOCUS_EVENTS`, `SYNC_OUTPUT`,
  `MOUSE_SGR` and `AUTO_WRAP`, exactly.
- `MOUSE_ANY` as normal tracking (mode 1000).
- `KITTY_KEYBOARD` as flag 1 (disambiguate) on the active screen.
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

Chosen direction, following the server-side review of PR #3. Nothing below
is implemented yet.

A hand-written `vt_state` object in `ViewportSnapshot` was considered and
rejected. Several of the fields (pending-wrap, DECSC, the kitty push stack)
cannot be written back through `ghostty_terminal_set`, three engines (Rust,
Swift, Web) would each need their own encoder or decoder and would drift,
and the list above still misses mode 2027 (grapheme cluster width, without
which ZWJ emoji wrap at the wrong column after a replay), soft-wrap metadata
and OSC 8 hyperlinks. Instead, snapshots take two tracks, negotiated per
client:

1. **Ghostty to Ghostty (daemon to the Apple client): native `GHOSTSNP`.**
   Both ends run libghostty-vt 1.1.0, which serializes and restores a whole
   terminal (`snapshot.h`; kore-vt already binds
   `ghostty_snapshot_encode_alloc` and the `ghostty_snapshot_decoder_*`
   functions in `crates/kore-vt/src/sys.rs`). The restore is lossless:
   pending-wrap, soft-wrap and reflow metadata, both screens, mode 2027, the
   kitty keyboard stack, the exact mouse mode (1000, 1002 or 1003) and the
   palette all come across. A client advertises support in `hello`/`sub`
   capability negotiation and the daemon then sends `GHOSTSNP` instead of
   `KORESNP1`. Scrollback paging and a compression budget still need to be
   designed for large histories.
2. **Cross-engine clients (Web/xterm.js, CLI): `KORESNP1` plus
   `restore_ansi`.** The daemon generates a `restore_ansi` string with
   libghostty's own formatter extras (`GHOSTTY_FORMATTER_OPT_EXTRAS` with
   `GHOSTTY_FORMATTER_EXTRA_*`: modes, scrolling region, tab stops, cursor,
   style, hyperlink, kitty keyboard, charsets, palette, pwd) and the client
   feeds it after the viewport ANSI. The formatter is the single source of
   this state, so no per-engine encoder is written by hand. Pending-wrap is
   not expressible as ANSI and stays lossy on this track. The same change
   should replace the hardcoded `cursor.style = 0` in kore-vt with the real
   DECSCUSR style.

Until one of these lands, `MOUSE_ANY` and `KITTY_KEYBOARD` stay lossy and the
items in "Not restored" are not carried by the protocol.

TODO: once the daemon sends `restore_ansi` (PR #9), feed it to the seeded
engine after the viewport ANSI in `KoreVTEngine.apply(_:)`. The key encoder
syncs from the engine before every key (`ghostty_key_encoder_set_from_terminal`),
so keys typed right after a seed would use the program's exact kitty
keyboard flags instead of flag 1.
