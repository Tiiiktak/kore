# Kore Apple app

Open `../KoreApp.xcodeproj` or build from `v2/apple`. The package pulls the official libghostty-vt 1.1.0 xcframework from release.files.ghostty.org on first resolve (`swift package resolve`) and verifies its checksum:

```sh
xcodebuild -project KoreApp.xcodeproj -scheme KoreApp -destination 'platform=macOS' CODE_SIGNING_ALLOWED=NO build
xcodebuild -project KoreApp.xcodeproj -scheme KoreApp -destination 'generic/platform=iOS Simulator' CODE_SIGNING_ALLOWED=NO build
```

The app connects to a Kore v2 daemon over REST and the terminal WebSocket. It groups blocks by `session_id`, keeps the authoritative server layout tree live, streams viewport snapshots and deltas, restores scrollback lazily, and sends terminal input with reconnect-safe sequence tracking. The ANSI/SGR parser and grid renderer provide styled text, CJK/emoji cell widths, underline styles and cursor placement. This is a transitional renderer: a full glyph-level renderer with selection, complete IME handling and a dedicated alternate-screen path remain future work.

A Metal renderer (`Sources/KoreProtocol/Render`, wrapped by `App/KoreMetalTerminalView.swift`) draws each pane's `KoreTerminalGrid`, produced by the pane's libghostty-vt engine (`TerminalMetalPaneView`). Launch the app with `-KoreMetalDemo YES`, or open the `Metal terminal` SwiftUI preview, to see it on a sample grid without a server.

To connect at launch, pass `-KoreAutoConnectURL http://127.0.0.1:port -KoreAutoConnectTokenFile /path/to/token`. Only launch arguments are read, the host must be loopback, and the token file must be a regular owner-only file of one line (at most 4 KiB); the token itself never appears in arguments.

Layout mutations (split, server zoom, close/restore, focus) are explicit server operations and update the shared layout. Undo-close entries can be restored from the workspace footer. `ui_prompt`, `open_url` and client-action messages are surfaced in the workspace UI where the daemon sends them.

The app permits HTTP to support private Kore endpoints. HTTP sends the bearer token in cleartext, so use HTTPS or a trusted network. Redirects are refused. Tokens are held in memory and cleared on disconnect, not persisted. Signing and provisioning are needed for physical devices and distribution.

The package requires macOS 15 and iOS 26 and has two products: `KoreProtocol` (wire types, ANSI parser, grid; the app links only this) and `KoreTerminalCore` (the engine below, which pulls in the xcframework). Add the `KoreTerminalCore` product to the app target before importing it.

`KoreTerminalCore` (`Sources/KoreTerminalCore`) wraps libghostty-vt 1.1.0 as `KoreVTEngine`: seed it with `apply(_:)` from a `TERM_VIEWPORT` snapshot, `feed(_:)` `TERM_DATA` payloads in order, and read frames with `snapshotGrid()` (a `KoreTerminalGrid` with dirty rows), scrollback with `historyRows(_:)` and selection text with `text(from:to:)`. Seeding restores only what the snapshot carries; [docs/snapshot-seeding.md](../docs/snapshot-seeding.md) lists what is lost.

**Check `KoreVTEngine.isSupported` before using the engine's output.** The xcframework has no x86_64 iOS simulator slice; on that slice `KoreVTEngine` is `KoreVTUnavailableEngine`, which has the same API (both conform to `KoreVTEngineInterface`) but returns blank grids, so the app must fall back to the ANSI renderer there.
