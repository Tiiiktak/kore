# Kore Apple app

Open `../KoreApp.xcodeproj`, or build from `v2/apple`:

```sh
xcodebuild -project KoreApp.xcodeproj -scheme KoreApp -destination 'platform=macOS' CODE_SIGNING_ALLOWED=NO build
xcodebuild -project KoreApp.xcodeproj -scheme KoreApp -destination 'generic/platform=iOS Simulator' CODE_SIGNING_ALLOWED=NO build
```

The app connects to a Kore v2 daemon over REST and the terminal WebSocket. It groups blocks by `session_id`, keeps the authoritative server layout tree live, streams viewport snapshots and deltas, restores scrollback lazily, and sends terminal input with reconnect-safe sequence tracking. The ANSI/SGR parser and grid renderer provide styled text, CJK/emoji cell widths, underline styles and cursor placement. This is a transitional renderer: a full glyph-level renderer with selection, complete IME handling and a dedicated alternate-screen path remain future work.

A Metal renderer (`Sources/KoreProtocol/Render`, wrapped by `App/KoreMetalTerminalView.swift`) draws a `KoreTerminalGrid` with a CoreText glyph atlas and instanced quads. It is not yet wired into the workspace; launch the app with `-KoreMetalDemo YES`, or open the `Metal terminal` SwiftUI preview, to see it on a sample grid.

Layout mutations (split, server zoom, close/restore, focus) are explicit server operations and update the shared layout. Undo-close entries can be restored from the workspace footer. `ui_prompt`, `open_url` and client-action messages are surfaced in the workspace UI where the daemon sends them.

The app permits HTTP to support private Kore endpoints. HTTP sends the bearer token in cleartext, so use HTTPS or a trusted network. Redirects are refused. Tokens are held in memory and cleared on disconnect, not persisted. Signing and provisioning are needed for physical devices and distribution.
