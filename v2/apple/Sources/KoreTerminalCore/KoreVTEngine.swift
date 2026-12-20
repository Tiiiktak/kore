// libghostty-vt 1.1.0 ships no x86_64 iOS simulator slice; there
// KoreVTEngine is KoreVTUnavailableEngine (see KoreVTUnavailableEngine.swift).
#if !(targetEnvironment(simulator) && arch(x86_64))
import Foundation
import GhosttyVt
import KoreProtocol

/// Client-side terminal emulator backed by the official libghostty-vt.
///
/// The engine replays the daemon's byte stream locally: seed it with a
/// `TERM_VIEWPORT` snapshot through `apply(_:)`, then `feed(_:)` every
/// `TERM_DATA` payload in sequence order, and call `snapshotGrid()` when the
/// renderer needs a frame. Queries in the stream (DSR, DA, ...) are parsed
/// but not answered; the daemon's own engine answers them on the PTY.
///
/// Check `KoreVTEngine.isSupported` before relying on grid contents. It is
/// false on the x86_64 iOS simulator, where libghostty-vt has no slice and
/// `KoreVTEngine` is `KoreVTUnavailableEngine`: same API, blank grids.
///
/// Not thread-safe. Confine each engine to one actor or queue.
public final class KoreVTEngine: KoreVTEngineInterface {
    /// Whether this build links libghostty-vt (false only on the x86_64
    /// iOS simulator).
    public static let isSupported = true

    public private(set) var cols: Int
    public private(set) var rows: Int
    public let scrollback: Int
    public let theme: KoreVTTheme

    private let terminal: GhosttyTerminal
    private let renderState: GhosttyRenderState
    private var rowIterator: GhosttyRenderStateRowIterator?
    private var rowCells: GhosttyRenderStateRowCells?
    private var cellPixelWidth: UInt32
    private var cellPixelHeight: UInt32
    private var cachedCells: [KoreCell]?
    private var utf8Scratch = [UInt8](repeating: 0, count: 64)
    private let mouseEncoder: GhosttyMouseEncoder
    private let mouseEvent: GhosttyMouseEvent
    private var mouseScratch = [UInt8](repeating: 0, count: 128)
    /// Created on the first key; synced from the terminal before each one.
    private lazy var keyEncoder = KoreKeyEncoder()
    /// Follows the primary screen's bottom row to count rows pruned from
    /// the top of the scrollback (`takePrunedRowCount()`).
    private var pruneMarker: GhosttyTrackedGridRef?
    private var pruneMarkerRow = 0

    /// The version string reported by the linked libghostty-vt.
    public static var libraryVersion: String {
        var info = GhosttyString()
        guard ghostty_build_info(GHOSTTY_BUILD_INFO_VERSION_STRING, &info) == GHOSTTY_SUCCESS else { return "unknown" }
        return string(from: info)
    }

    /// - Parameters:
    ///   - scrollback: Maximum scrollback lines kept for the primary screen;
    ///     0 disables scrollback.
    ///   - cellPixelWidth/cellPixelHeight: Cell size reported to programs
    ///     through size reports and used for image placement.
    public init(cols: Int, rows: Int, scrollback: Int = 10_000, theme: KoreVTTheme = .kore,
                cellPixelWidth: Int = 8, cellPixelHeight: Int = 16) {
        self.cols = Self.clampDimension(cols)
        self.rows = Self.clampDimension(rows)
        self.scrollback = max(0, scrollback)
        self.theme = theme
        self.cellPixelWidth = UInt32(clamping: max(1, cellPixelWidth))
        self.cellPixelHeight = UInt32(clamping: max(1, cellPixelHeight))

        var terminal: GhosttyTerminal?
        let created = ghostty_terminal_new(nil, &terminal, UInt16(self.cols), UInt16(self.rows))
        precondition(created == GHOSTTY_SUCCESS && terminal != nil, "ghostty_terminal_new failed: \(created.rawValue)")
        self.terminal = terminal!

        var renderState: GhosttyRenderState?
        let stateCreated = ghostty_render_state_new(nil, &renderState)
        precondition(stateCreated == GHOSTTY_SUCCESS && renderState != nil, "ghostty_render_state_new failed: \(stateCreated.rawValue)")
        self.renderState = renderState!

        precondition(ghostty_render_state_row_iterator_new(nil, &rowIterator) == GHOSTTY_SUCCESS)
        precondition(ghostty_render_state_row_cells_new(nil, &rowCells) == GHOSTTY_SUCCESS)

        var mouseEncoder: GhosttyMouseEncoder?
        precondition(ghostty_mouse_encoder_new(nil, &mouseEncoder) == GHOSTTY_SUCCESS && mouseEncoder != nil)
        self.mouseEncoder = mouseEncoder!
        var mouseEvent: GhosttyMouseEvent?
        precondition(ghostty_mouse_event_new(nil, &mouseEvent) == GHOSTTY_SUCCESS && mouseEvent != nil)
        self.mouseEvent = mouseEvent!
        // Report motion only when the pointer enters another cell, like
        // xterm and Ghostty.
        var trackLastCell = true
        _ = ghostty_mouse_encoder_set(self.mouseEncoder, GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, &trackLastCell)

        applyConfiguration()
        _ = ghostty_terminal_resize(self.terminal, UInt16(self.cols), UInt16(self.rows), self.cellPixelWidth, self.cellPixelHeight)
    }

    /// Creates an engine already seeded from a daemon viewport snapshot.
    public convenience init(snapshot: ViewportSnapshot, scrollback: Int = 10_000, theme: KoreVTTheme = .kore) {
        self.init(cols: Int(snapshot.size.cols), rows: Int(snapshot.size.rows), scrollback: scrollback, theme: theme)
        apply(snapshot)
    }

    deinit {
        ghostty_tracked_grid_ref_free(pruneMarker)
        ghostty_mouse_event_free(mouseEvent)
        ghostty_mouse_encoder_free(mouseEncoder)
        ghostty_render_state_row_cells_free(rowCells)
        ghostty_render_state_row_iterator_free(rowIterator)
        ghostty_render_state_free(renderState)
        ghostty_terminal_free(terminal)
    }

    // MARK: - Input

    public func feed(_ bytes: Data) {
        guard !bytes.isEmpty else { return }
        bytes.withUnsafeBytes { raw in
            let buffer = raw.bindMemory(to: UInt8.self)
            ghostty_terminal_vt_write(terminal, buffer.baseAddress, buffer.count)
        }
    }

    public func feed(_ bytes: [UInt8]) {
        guard !bytes.isEmpty else { return }
        bytes.withUnsafeBufferPointer { ghostty_terminal_vt_write(terminal, $0.baseAddress, $0.count) }
    }

    public func feed(_ text: String) {
        var text = text
        text.withUTF8 { buffer in
            guard !buffer.isEmpty else { return }
            ghostty_terminal_vt_write(terminal, buffer.baseAddress, buffer.count)
        }
    }

    // MARK: - Geometry and lifecycle

    /// Resizes the grid. The primary screen reflows when wraparound is on.
    /// If libghostty rejects the size (e.g. out of memory), the engine keeps
    /// its previous size and `cols`/`rows` still describe the terminal.
    public func resize(cols: Int, rows: Int, cellPixelWidth: Int? = nil, cellPixelHeight: Int? = nil) {
        let newCols = Self.clampDimension(cols)
        let newRows = Self.clampDimension(rows)
        let newWidth = cellPixelWidth.map { UInt32(clamping: max(1, $0)) } ?? self.cellPixelWidth
        let newHeight = cellPixelHeight.map { UInt32(clamping: max(1, $0)) } ?? self.cellPixelHeight
        guard ghostty_terminal_resize(terminal, UInt16(newCols), UInt16(newRows), newWidth, newHeight) == GHOSTTY_SUCCESS
        else { return }
        self.cols = newCols
        self.rows = newRows
        self.cellPixelWidth = newWidth
        self.cellPixelHeight = newHeight
        cachedCells = nil
        syncMouseSize()
        // Reflow renumbers rows; start counting again from here.
        dropPruneMarker()
    }

    /// Full reset (RIS): clears screen, scrollback, modes, title and cwd. The
    /// size and theme are kept.
    public func reset() {
        ghostty_terminal_reset(terminal)
        // RIS keeps OSC 4/10/11/12 color overrides; drop them so a re-seed
        // after a seq_gap starts from the theme like a fresh engine.
        feed("\u{1B}]104\u{1B}\\\u{1B}]110\u{1B}\\\u{1B}]111\u{1B}\\\u{1B}]112\u{1B}\\")
        applyConfiguration()
        cachedCells = nil
        dropPruneMarker()
    }

    // MARK: - Scrollback pruning

    /// Rows removed from the top of the primary screen's scrollback since
    /// the previous call (or since a reset or resize, which start the count
    /// again at 0). Once the scrollback is full, every new line prunes the
    /// oldest one while `scrollbackRowCount` stays the same; callers that
    /// keep positions in scrollback coordinates shift them by this count.
    /// libghostty prunes whole pages (hundreds of rows) at a time. Nil means
    /// the count is unknown: the pruning reached the row measured from, so
    /// every row that existed at the previous call is gone.
    public func takePrunedRowCount() -> Int? {
        var pruned: Int? = 0
        if let marker = pruneMarker {
            var point = GhosttyPointCoordinate()
            if ghostty_tracked_grid_ref_point(marker, GHOSTTY_POINT_TAG_SCREEN, &point) == GHOSTTY_SUCCESS {
                pruned = max(0, pruneMarkerRow - Int(point.y))
            } else {
                pruned = nil
            }
        }
        placePruneMarker()
        return pruned
    }

    /// A row's screen-space index is the number of rows above it, which
    /// only falls when rows above are pruned. The marker sits on the
    /// primary screen's bottom row; on the alternate screen the existing
    /// marker is kept, since the primary screen does not change there.
    private func placePruneMarker() {
        guard !isAlternateScreen else { return }
        let row = getSize(GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS) + rows - 1
        var target = GhosttyPoint()
        target.tag = GHOSTTY_POINT_TAG_SCREEN
        target.value.coordinate = GhosttyPointCoordinate(x: 0, y: UInt32(clamping: max(0, row)))
        if let marker = pruneMarker {
            guard ghostty_tracked_grid_ref_set(marker, terminal, target) == GHOSTTY_SUCCESS else { return }
        } else {
            var marker: GhosttyTrackedGridRef?
            guard ghostty_terminal_grid_ref_track(terminal, target, &marker) == GHOSTTY_SUCCESS, let marker else { return }
            pruneMarker = marker
        }
        pruneMarkerRow = row
    }

    private func dropPruneMarker() {
        ghostty_tracked_grid_ref_free(pruneMarker)
        pruneMarker = nil
        pruneMarkerRow = 0
    }

    /// Replaces all terminal state with a daemon `TERM_VIEWPORT` snapshot.
    ///
    /// Call this for the first snapshot of a subscription and again whenever
    /// the daemon reports a `seq_gap`, then feed `TERM_DATA` payloads whose
    /// bytes come after `snapshot.seq`. The steps follow kore-vt's
    /// `restore_snapshot`.
    ///
    /// The result approximates the daemon's engine but is not identical: the
    /// snapshot carries screen contents, cursor, title, cwd and `mode_bits`,
    /// and nothing else. Scroll region, the SGR pen, origin and insert modes,
    /// pending-wrap, charsets and tab stops start from defaults; `mouseAny`
    /// becomes normal (1000) tracking and `kittyKeyboard` becomes flag 1.
    /// `docs/snapshot-seeding.md` lists the gaps and a protocol follow-up.
    public func apply(_ snapshot: ViewportSnapshot) {
        reset()
        let size = snapshot.size
        if size.cols > 0 && size.rows > 0 {
            resize(
                cols: Int(size.cols), rows: Int(size.rows),
                cellPixelWidth: size.pixelW > 0 ? Int(size.pixelW / size.cols) : nil,
                cellPixelHeight: size.pixelH > 0 ? Int(size.pixelH / size.rows) : nil
            )
        }
        if !snapshot.scrollbackANSI.isEmpty {
            feed(snapshot.scrollbackANSI)
            // Drop the history's last SGR before the line feeds: with a
            // background set, each scrolled-in row would be painted with it
            // (background color erase).
            feed("\u{1B}[0m")
            // One line feed per screen row pushes every history line above
            // the screen; the erase below would otherwise drop the ones still
            // on it. kore-vt's restore_snapshot does the same.
            feed(String(repeating: "\r\n", count: rows))
        }
        if snapshot.modeBits & KoreTerminalMode.altScreen != 0 {
            feed("\u{1B}[?1049h")
        }
        // Erase with a default pen even when the viewport is empty (e.g.
        // right after `clear`), so nothing from the history replay remains.
        if !snapshot.scrollbackANSI.isEmpty || !snapshot.viewportANSI.isEmpty {
            feed("\u{1B}[0m\u{1B}[H\u{1B}[2J")
            feed(snapshot.viewportANSI)
        }
        let cursorCol = min(Int(snapshot.cursor.x), cols - 1)
        let cursorRow = min(Int(snapshot.cursor.y), rows - 1)
        feed("\u{1B}[\(cursorRow + 1);\(cursorCol + 1)H")
        // `cursor.style` carries the DECSCUSR parameter; 0 keeps the default.
        if (1...6).contains(snapshot.cursor.style) {
            feed("\u{1B}[\(snapshot.cursor.style) q")
        }

        setMode(.cursorVisible, snapshot.cursor.visible)
        let bits = snapshot.modeBits
        setMode(.bracketedPaste, bits & KoreTerminalMode.bracketedPaste != 0)
        setMode(.cursorKeys, bits & KoreTerminalMode.appCursorKeys != 0)
        setMode(.focusEvent, bits & KoreTerminalMode.focusEvents != 0)
        setMode(.synchronizedOutput, bits & KoreTerminalMode.syncOutput != 0)
        setMode(.mouseFormatSGR, bits & KoreTerminalMode.mouseSGR != 0)
        setMode(.wraparound, bits & KoreTerminalMode.autoWrap != 0)
        // `mouseAny` does not say which tracking mode (1000/1002/1003) the
        // program enabled, so normal tracking is the only safe choice.
        if bits & KoreTerminalMode.mouseAny != 0 {
            setMode(.mouseEventNormal, true)
        }
        // `kittyKeyboard` only says the flags were non-zero. Push the
        // disambiguate flag (1), the base level every kitty-aware program
        // requests; it lands on the active screen's stack, as on the daemon.
        if bits & KoreTerminalMode.kittyKeyboard != 0 {
            feed("\u{1B}[>1u")
        }

        if !snapshot.title.isEmpty { setString(GHOSTTY_TERMINAL_OPT_TITLE, snapshot.title) }
        if !snapshot.cwd.isEmpty { setString(GHOSTTY_TERMINAL_OPT_PWD, snapshot.cwd) }
        cachedCells = nil
    }

    // MARK: - State

    public var title: String {
        String(Self.string(from: getString(GHOSTTY_TERMINAL_DATA_TITLE)).prefix(Self.maxTitleCharacters))
    }

    /// Working directory from OSC 7 (decoded from its `file://` URI), OSC 9
    /// or OSC 1337 CurrentDir.
    public var cwd: String {
        String(Self.decodePwd(Self.string(from: getString(GHOSTTY_TERMINAL_DATA_PWD))).prefix(Self.maxCwdCharacters))
    }

    public var isAlternateScreen: Bool {
        var screen = GHOSTTY_TERMINAL_SCREEN_PRIMARY
        return ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_ACTIVE_SCREEN, &screen) == GHOSTTY_SUCCESS
            && screen == GHOSTTY_TERMINAL_SCREEN_ALTERNATE
    }

    /// Mode bits in the daemon's `mode_bits` layout (`KoreTerminalMode`).
    /// `canonicalEcho` is never set: it reflects the PTY's termios, which is
    /// not visible in the VT stream.
    public var modeBits: UInt32 {
        var bits: UInt32 = 0
        if isAlternateScreen { bits |= KoreTerminalMode.altScreen }
        if getBool(GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE) { bits |= KoreTerminalMode.cursorVisible }
        if getBool(GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING) { bits |= KoreTerminalMode.mouseAny }
        if mode(.bracketedPaste) { bits |= KoreTerminalMode.bracketedPaste }
        if mode(.cursorKeys) { bits |= KoreTerminalMode.appCursorKeys }
        if mode(.focusEvent) { bits |= KoreTerminalMode.focusEvents }
        if mode(.synchronizedOutput) { bits |= KoreTerminalMode.syncOutput }
        if mode(.mouseFormatSGR) { bits |= KoreTerminalMode.mouseSGR }
        if mode(.wraparound) { bits |= KoreTerminalMode.autoWrap }
        var kittyFlags: UInt8 = 0
        if ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_KITTY_KEYBOARD_FLAGS, &kittyFlags) == GHOSTTY_SUCCESS,
           kittyFlags != 0 {
            bits |= KoreTerminalMode.kittyKeyboard
        }
        return bits
    }

    /// Cursor position in the active area, regardless of viewport scrolling.
    public var cursorPosition: KoreVTPoint {
        KoreVTPoint(row: Int(getU16(GHOSTTY_TERMINAL_DATA_CURSOR_Y)), col: Int(getU16(GHOSTTY_TERMINAL_DATA_CURSOR_X)))
    }

    /// Rows of scrollback above the screen; always 0 on the alternate screen.
    public var scrollbackRowCount: Int {
        isAlternateScreen ? 0 : getSize(GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS)
    }

    // MARK: - Rendering

    /// Captures the visible screen. `dirtyRows` lists the rows that changed
    /// since the previous call (`nil` after a resize, reset or other global
    /// change), and unchanged rows are reused from the previous capture.
    public func snapshotGrid() -> KoreTerminalGrid {
        let updated = ghostty_render_state_update(renderState, terminal)

        var colors = GhosttyRenderStateColors()
        colors.size = MemoryLayout<GhosttyRenderStateColors>.stride
        let haveColors = ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_COLORS, &colors) == GHOSTTY_SUCCESS
        let palette = haveColors ? Self.paletteArray(colors.palette) : theme.paletteRGB()
        let gridCursor = cursor()

        // Move the cached cells out of the engine so updating them in place
        // does not copy the buffer once the renderer has released its grid.
        var previous = cachedCells
        cachedCells = nil
        var cells: [KoreCell]
        var dirtyRows: IndexSet?
        if updated == GHOSTTY_SUCCESS,
           ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &rowIterator) == GHOSTTY_SUCCESS {
            var dirty = GHOSTTY_RENDER_STATE_DIRTY_FULL
            _ = ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_DIRTY, &dirty)

            if previous?.count == cols * rows, dirty != GHOSTTY_RENDER_STATE_DIRTY_FULL {
                cells = previous ?? []
                previous = nil
                var changed = IndexSet()
                var y: UInt16 = 0
                while ghostty_render_state_row_iterator_next_dirty(rowIterator, &y) {
                    guard Int(y) < rows else { continue }
                    readRow(Int(y), into: &cells, palette: palette)
                    changed.insert(Int(y))
                }
                dirtyRows = changed
            } else {
                cells = Array(repeating: .blank, count: cols * rows)
                var y = 0
                while y < rows && ghostty_render_state_row_iterator_next(rowIterator) {
                    readRow(y, into: &cells, palette: palette)
                    y += 1
                }
            }
            _ = ghostty_render_state_clean(renderState)
            cachedCells = cells
        } else {
            cells = Array(repeating: .blank, count: cols * rows)
        }

        var grid = KoreTerminalGrid(
            cols: cols, rows: rows, cells: cells,
            defaultForeground: haveColors ? KoreANSIColor(colors.foreground) : theme.foreground,
            defaultBackground: haveColors ? KoreANSIColor(colors.background) : theme.background
        )
        grid.dirtyRows = dirtyRows
        grid.modeBits = modeBits
        grid.isAlternateScreen = isAlternateScreen
        grid.title = title
        grid.cwd = cwd
        grid.cursor = gridCursor
        return grid
    }

    /// Reads scrollback rows for history rendering. Row 0 is the oldest
    /// line; valid indices are `0..<scrollbackRowCount`. Out-of-range parts
    /// of `range` are dropped.
    public func historyRows(_ range: Range<Int>) -> [[KoreCell]] {
        let total = scrollbackRowCount
        let lower = max(0, range.lowerBound)
        let upper = min(total, range.upperBound)
        guard lower < upper else { return [] }

        var restore = GhosttyTerminalScrollViewport()
        var scrollbar = GhosttyTerminalScrollbar()
        if getBool(GHOSTTY_TERMINAL_DATA_VIEWPORT_ACTIVE)
            || ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_SCROLLBAR, &scrollbar) != GHOSTTY_SUCCESS {
            restore.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM
        } else {
            restore.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW
            restore.value.row = Int(scrollbar.offset)
        }
        defer { _ = ghostty_terminal_scroll_viewport(terminal, restore) }

        let palette = terminalPalette()
        var result: [[KoreCell]] = []
        result.reserveCapacity(upper - lower)
        var next = lower
        // Viewport lookups are cheap while screen/history lookups walk the
        // page list, so page the viewport over the requested rows instead.
        while next < upper {
            var scroll = GhosttyTerminalScrollViewport()
            scroll.tag = GHOSTTY_TERMINAL_SCROLL_VIEWPORT_ROW
            scroll.value.row = next
            guard ghostty_terminal_scroll_viewport(terminal, scroll) == GHOSTTY_SUCCESS,
                  ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_SCROLLBAR, &scrollbar) == GHOSTTY_SUCCESS
            else { break }
            let top = Int(scrollbar.offset)
            guard top <= next, next < top + rows else { break }
            let end = min(upper, top + rows)
            for screenRow in next..<end {
                result.append(readRowByReference(viewportRow: screenRow - top, palette: palette))
            }
            next = end
        }
        return result
    }

    /// Plain text between two cells, inclusive, as copied to a clipboard.
    /// Soft-wrapped lines are joined when `unwrap` is true and trailing
    /// spaces are trimmed. Returns `nil` when either point is out of range.
    public func text(from start: KoreVTPoint, to end: KoreVTPoint, in space: KoreVTCoordinateSpace = .screen,
                     rectangle: Bool = false, unwrap: Bool = true) -> String? {
        guard let startRef = gridRef(start, space), let endRef = gridRef(end, space) else { return nil }
        var selection = GhosttySelection(start: startRef, end: endRef, rectangle: rectangle)
        return format(selection: &selection, unwrap: unwrap)
    }

    /// Plain text of the visible screen, one line per row, trailing blank
    /// lines and trailing spaces removed.
    public func viewportText() -> String {
        text(from: KoreVTPoint(row: 0, col: 0), to: KoreVTPoint(row: rows - 1, col: cols - 1),
             in: .viewport, unwrap: false) ?? ""
    }

    // MARK: - Mouse

    /// Whether a mouse tracking mode (9, 1000, 1002 or 1003) is on.
    public var reportsMouse: Bool {
        getBool(GHOSTTY_TERMINAL_DATA_MOUSE_TRACKING)
    }

    /// Whether DEC focus reporting (mode 1004) is enabled.
    public var focusReportingEnabled: Bool {
        mode(.focusEvent)
    }

    /// Encodes one mouse event at a 0-based screen cell with libghostty's
    /// mouse encoder, using the tracking mode (9/1000/1002/1003) and format
    /// (X10/1005/1006/1015/1016) the program set. The cell is clamped into
    /// the grid first. `button` nil is motion with no button; `buttonsHeld`
    /// says whether any button is down, which mode 1002 needs to report drags.
    /// Motion that stays in the cell of the previous report is dropped.
    /// Returns empty data when the current modes do not report the event.
    public func encodeMouse(_ action: KoreMouseAction, button: KoreMouseButton?, cell: KoreGridPoint,
                            modifiers: KoreMouseModifiers = [], buttonsHeld: Bool = false) -> Data {
        _ = ghostty_mouse_encoder_set_from_terminal(mouseEncoder, terminal)
        syncMouseSize()
        var anyPressed = buttonsHeld
        _ = ghostty_mouse_encoder_set(mouseEncoder, GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, &anyPressed)

        _ = ghostty_mouse_event_set_action(mouseEvent, Self.ghosttyAction(action))
        if let button {
            _ = ghostty_mouse_event_set_button(mouseEvent, Self.ghosttyButton(button))
        } else {
            _ = ghostty_mouse_event_clear_button(mouseEvent)
        }
        _ = ghostty_mouse_event_set_mods(mouseEvent, Self.ghosttyMods(modifiers))
        // One pixel per cell (see syncMouseSize); the cell centre avoids
        // rounding at cell edges.
        let col = min(max(cell.col, 0), cols - 1)
        let row = min(max(cell.row, 0), rows - 1)
        _ = ghostty_mouse_event_set_position(mouseEvent, GhosttyMousePosition(x: Float(col) + 0.5, y: Float(row) + 0.5))

        for _ in 0..<2 {
            var written = 0
            let result = mouseScratch.withUnsafeMutableBufferPointer {
                ghostty_mouse_encoder_encode(mouseEncoder, mouseEvent, $0.baseAddress, $0.count, &written)
            }
            if result == GHOSTTY_SUCCESS { return Data(mouseScratch.prefix(written)) }
            guard result == GHOSTTY_OUT_OF_SPACE, written > mouseScratch.count else { break }
            mouseScratch = [UInt8](repeating: 0, count: written)
        }
        return Data()
    }

    /// Wheel input for `lines` notches (positive scrolls toward older
    /// output, i.e. wheel up), following Ghostty:
    /// - mouse reporting on: one wheel-button press per notch at `cell`
    ///   (empty data when the mode, e.g. X10 mode 9, does not report wheels);
    /// - otherwise, on the alternate screen with alternate scroll (1007) on:
    ///   one up/down arrow per notch, `ESC O A` under DECCKM, so pagers such
    ///   as less and man scroll;
    /// - otherwise nil, and the caller scrolls its own view.
    public func encodeWheel(lines: Int, cell: KoreGridPoint, modifiers: KoreMouseModifiers = []) -> Data? {
        let count = lines.magnitude
        if reportsMouse {
            guard count > 0 else { return Data() }
            var data = Data()
            for _ in 0..<count {
                data.append(encodeMouse(.press, button: lines > 0 ? .wheelUp : .wheelDown, cell: cell,
                                        modifiers: modifiers, buttonsHeld: false))
            }
            return data
        }
        guard isAlternateScreen, mode(.mouseAlternateScroll) else { return nil }
        guard count > 0 else { return Data() }
        let arrow = KoreTerminalInput.key(lines > 0 ? .arrowUp : .arrowDown,
                                          applicationCursorKeys: mode(.cursorKeys))
        var data = Data()
        for _ in 0..<count { data.append(arrow) }
        return data
    }

    // MARK: - Keyboard and paste

    /// Encodes one key with libghostty's key encoder after taking the
    /// terminal's current key modes (DECCKM, keypad mode, DECBKM,
    /// alt-esc-prefix, modifyOtherKeys, kitty flags). `optionAsAlt` is the
    /// app setting, which the terminal does not carry. Empty when the key
    /// sends nothing.
    public func encodeKey(_ event: KoreKeyEvent, optionAsAlt: KoreOptionAsAlt = .none) -> Data {
        keyEncoder.sync(from: terminal)
        keyEncoder.optionAsAlt = optionAsAlt
        return keyEncoder.encode(event)
    }

    /// Clipboard text as the program should receive it, framed by
    /// bracketed-paste markers when mode 2004 is on (`KoreTerminalPaste`).
    public func encodePaste(_ text: String) -> Data {
        KoreTerminalPaste.encode(text, bracketed: mode(.bracketedPaste))
    }

    /// The encoder sees a surface of one pixel per cell, so positions are
    /// cell coordinates. Setting an unchanged size is a no-op and keeps the
    /// motion dedup cell.
    private func syncMouseSize() {
        var size = GhosttyMouseEncoderSize()
        size.size = MemoryLayout<GhosttyMouseEncoderSize>.stride
        size.screen_width = UInt32(cols)
        size.screen_height = UInt32(rows)
        size.cell_width = 1
        size.cell_height = 1
        _ = ghostty_mouse_encoder_set(mouseEncoder, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size)
    }

    private static func ghosttyAction(_ action: KoreMouseAction) -> GhosttyMouseAction {
        switch action {
        case .press: return GHOSTTY_MOUSE_ACTION_PRESS
        case .release: return GHOSTTY_MOUSE_ACTION_RELEASE
        case .motion: return GHOSTTY_MOUSE_ACTION_MOTION
        }
    }

    private static func ghosttyButton(_ button: KoreMouseButton) -> GhosttyMouseButton {
        switch button {
        case .left: return GHOSTTY_MOUSE_BUTTON_LEFT
        case .middle: return GHOSTTY_MOUSE_BUTTON_MIDDLE
        case .right: return GHOSTTY_MOUSE_BUTTON_RIGHT
        case .wheelUp: return GHOSTTY_MOUSE_BUTTON_FOUR
        case .wheelDown: return GHOSTTY_MOUSE_BUTTON_FIVE
        case .wheelLeft: return GHOSTTY_MOUSE_BUTTON_SIX
        case .wheelRight: return GHOSTTY_MOUSE_BUTTON_SEVEN
        }
    }

    private static func ghosttyMods(_ modifiers: KoreMouseModifiers) -> GhosttyMods {
        var mods: GhosttyMods = 0
        if modifiers.contains(.shift) { mods |= GhosttyMods(GHOSTTY_MODS_SHIFT) }
        if modifiers.contains(.option) { mods |= GhosttyMods(GHOSTTY_MODS_ALT) }
        if modifiers.contains(.control) { mods |= GhosttyMods(GHOSTTY_MODS_CTRL) }
        if modifiers.contains(.command) { mods |= GhosttyMods(GHOSTTY_MODS_SUPER) }
        return mods
    }

    // MARK: - Private helpers

    private static let maxTitleCharacters = 200
    private static let maxCwdCharacters = 400

    private static func clampDimension(_ value: Int) -> Int {
        min(max(value, 1), Int(UInt16.max))
    }

    private func applyConfiguration() {
        var maxLines = scrollback
        // Mirrors kore-vt: the library's default byte budget (10 kB) would
        // cap history far below the line limit.
        var maxBytes = scrollback == 0 ? 0 : max(scrollback.multipliedReportingOverflow(by: 4096).overflow ? Int.max : scrollback * 4096, 4 * 1024 * 1024)
        _ = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &maxBytes)
        _ = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_LINES, &maxLines)

        var foreground = GhosttyColorRgb(theme.foreground)
        var background = GhosttyColorRgb(theme.background)
        _ = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &foreground)
        _ = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &background)
        if let cursor = theme.cursor {
            var rgb = GhosttyColorRgb(cursor)
            _ = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, &rgb)
        }
        var palette = theme.paletteRGB()
        palette.withUnsafeMutableBufferPointer {
            _ = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_COLOR_PALETTE, $0.baseAddress)
        }
    }

    private func cursor() -> KoreGridCursor {
        var state = GhosttyRenderStateCursor()
        state.size = MemoryLayout<GhosttyRenderStateCursor>.stride
        let position = cursorPosition
        guard ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_CURSOR, &state) == GHOSTTY_SUCCESS else {
            return KoreGridCursor(col: position.col, row: position.row,
                                  visible: getBool(GHOSTTY_TERMINAL_DATA_CURSOR_VISIBLE))
        }
        let shape: KoreCursorShape
        switch state.visual_style {
        case GHOSTTY_CURSOR_STYLE_BAR: shape = .bar
        case GHOSTTY_CURSOR_STYLE_UNDERLINE: shape = .underline
        default: shape = .block
        }
        guard state.viewport_has_value else {
            return KoreGridCursor(col: position.col, row: position.row, visible: false, shape: shape, blinking: state.blinking)
        }
        // On the right half of a wide character the cursor is drawn over the
        // whole character, starting at its left half.
        let col = state.wide_tail ? max(0, Int(state.viewport_x) - 1) : Int(state.viewport_x)
        return KoreGridCursor(col: col, row: Int(state.viewport_y), visible: state.visible,
                              shape: shape, blinking: state.blinking)
    }

    private func readRow(_ y: Int, into cells: inout [KoreCell], palette: [GhosttyColorRgb]) {
        let base = y * cols
        guard ghostty_render_state_row_get(rowIterator, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &rowCells) == GHOSTTY_SUCCESS else {
            for x in 0..<cols { cells[base + x] = .blank }
            return
        }
        var x = 0
        while x < cols && ghostty_render_state_row_cells_next(rowCells) {
            cells[base + x] = readRenderCell(x: x, y: y, palette: palette)
            x += 1
        }
        while x < cols {
            cells[base + x] = .blank
            x += 1
        }
    }

    private func readRenderCell(x: Int, y: Int, palette: [GhosttyColorRgb]) -> KoreCell {
        var raw: GhosttyCell = 0
        _ = ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW, &raw)

        var style = GhosttyStyle()
        var hasStyling = false
        if ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_HAS_STYLING, &hasStyling) == GHOSTTY_SUCCESS,
           hasStyling {
            _ = ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE, &style)
        }

        var foreground = GhosttyColorRgb()
        var background = GhosttyColorRgb()
        let hasForeground = ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR, &foreground) == GHOSTTY_SUCCESS
        let hasBackground = ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR, &background) == GHOSTTY_SUCCESS

        var hyperlink: String?
        if GhosttyCellConversion.cellHasHyperlink(raw),
           var ref = gridRef(KoreVTPoint(row: y, col: x), .viewport) {
            hyperlink = GhosttyCellConversion.hyperlink(at: &ref)
        }

        let parts = GhosttyCellParts(
            text: renderCellText(),
            wide: GhosttyCellConversion.cellWide(raw),
            style: style,
            foreground: hasForeground ? foreground : nil,
            background: hasBackground ? background : nil,
            hyperlink: hyperlink
        )
        return GhosttyCellConversion.cell(from: parts, palette: palette)
    }

    private func renderCellText() -> String {
        for _ in 0..<2 {
            var buffer = GhosttyBuffer()
            let result: GhosttyResult = utf8Scratch.withUnsafeMutableBufferPointer { bytes in
                buffer.ptr = bytes.baseAddress
                buffer.cap = bytes.count
                return ghostty_render_state_row_cells_get(rowCells, GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8, &buffer)
            }
            if result == GHOSTTY_SUCCESS {
                return String(decoding: utf8Scratch.prefix(buffer.len), as: UTF8.self)
            }
            guard result == GHOSTTY_OUT_OF_SPACE, buffer.len > utf8Scratch.count else { break }
            utf8Scratch = [UInt8](repeating: 0, count: buffer.len)
        }
        return ""
    }

    private func readRowByReference(viewportRow: Int, palette: [GhosttyColorRgb]) -> [KoreCell] {
        (0..<cols).map { col in
            guard var ref = gridRef(KoreVTPoint(row: viewportRow, col: col), .viewport) else { return .blank }
            return GhosttyCellConversion.cell(at: &ref, palette: palette)
        }
    }

    private func gridRef(_ point: KoreVTPoint, _ space: KoreVTCoordinateSpace) -> GhosttyGridRef? {
        guard point.row >= 0, point.col >= 0, point.col <= Int(UInt16.max), point.row <= Int(UInt32.max) else { return nil }
        var target = GhosttyPoint()
        target.tag = space.tag
        target.value.coordinate = GhosttyPointCoordinate(x: UInt16(point.col), y: UInt32(point.row))
        var ref = GhosttyGridRef()
        guard ghostty_terminal_grid_ref(terminal, target, &ref) == GHOSTTY_SUCCESS else { return nil }
        return ref
    }

    private func format(selection: inout GhosttySelection, unwrap: Bool) -> String? {
        var formatter: GhosttyFormatter?
        guard ghostty_formatter_terminal_new(nil, &formatter, terminal) == GHOSTTY_SUCCESS, let formatter else { return nil }
        defer { ghostty_formatter_free(formatter) }

        var emit = GHOSTTY_FORMATTER_FORMAT_PLAIN
        var unwrap = unwrap
        var trim = true
        var extras: GhosttyFormatterExtras = 0
        _ = ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_EMIT, &emit)
        _ = ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_UNWRAP, &unwrap)
        _ = ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_TRIM, &trim)
        _ = ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_EXTRAS, &extras)
        guard ghostty_formatter_set(formatter, GHOSTTY_FORMATTER_OPT_SELECTION, &selection) == GHOSTTY_SUCCESS else { return nil }

        var output: UnsafeMutablePointer<UInt8>?
        var length = 0
        guard ghostty_formatter_format_alloc(formatter, nil, &output, &length) == GHOSTTY_SUCCESS else { return nil }
        defer { ghostty_free(nil, output, length) }
        guard let output, length > 0 else { return "" }
        return String(decoding: UnsafeBufferPointer(start: output, count: length), as: UTF8.self)
    }

    private func terminalPalette() -> [GhosttyColorRgb] {
        var palette = [GhosttyColorRgb](repeating: GhosttyColorRgb(), count: 256)
        let result = palette.withUnsafeMutableBufferPointer {
            ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_COLOR_PALETTE, $0.baseAddress)
        }
        return result == GHOSTTY_SUCCESS ? palette : theme.paletteRGB()
    }

    private static func paletteArray<T>(_ tuple: T) -> [GhosttyColorRgb] {
        withUnsafeBytes(of: tuple) { Array($0.bindMemory(to: GhosttyColorRgb.self).prefix(256)) }
    }

    // MARK: Modes

    private enum Mode: UInt16 {
        case cursorKeys = 1
        case wraparound = 7
        case cursorVisible = 25
        case mouseEventNormal = 1000
        case focusEvent = 1004
        case mouseFormatSGR = 1006
        case mouseAlternateScroll = 1007
        case bracketedPaste = 2004
        case synchronizedOutput = 2026

        /// All of these are DEC private modes, so the ANSI bit (15) is clear.
        var packed: GhosttyMode { rawValue & 0x7FFF }
    }

    private func mode(_ mode: Mode) -> Bool {
        var config = GhosttyTerminalModeConfig(mode: mode.packed, value: false)
        return ghostty_terminal_get(terminal, GHOSTTY_TERMINAL_DATA_MODE, &config) == GHOSTTY_SUCCESS && config.value
    }

    private func setMode(_ mode: Mode, _ value: Bool) {
        var config = GhosttyTerminalModeConfig(mode: mode.packed, value: value)
        _ = ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_MODE, &config)
    }

    // MARK: Typed getters

    private func getBool(_ key: GhosttyTerminalData) -> Bool {
        var value = false
        return ghostty_terminal_get(terminal, key, &value) == GHOSTTY_SUCCESS && value
    }

    private func getU16(_ key: GhosttyTerminalData) -> UInt16 {
        var value: UInt16 = 0
        return ghostty_terminal_get(terminal, key, &value) == GHOSTTY_SUCCESS ? value : 0
    }

    private func getSize(_ key: GhosttyTerminalData) -> Int {
        var value = 0
        return ghostty_terminal_get(terminal, key, &value) == GHOSTTY_SUCCESS ? value : 0
    }

    private func getString(_ key: GhosttyTerminalData) -> GhosttyString {
        var value = GhosttyString()
        return ghostty_terminal_get(terminal, key, &value) == GHOSTTY_SUCCESS ? value : GhosttyString()
    }

    private func setString(_ option: GhosttyTerminalOption, _ string: String) {
        var string = string
        string.withUTF8 { bytes in
            var value = GhosttyString(ptr: bytes.baseAddress, len: bytes.count)
            _ = ghostty_terminal_set(terminal, option, &value)
        }
    }

    private static func string(from value: GhosttyString) -> String {
        guard let pointer = value.ptr, value.len > 0 else { return "" }
        return String(decoding: UnsafeBufferPointer(start: pointer, count: value.len), as: UTF8.self)
    }

    /// OSC 7 reports `file://host/path` with percent-encoding; other sources
    /// report a bare path.
    static func decodePwd(_ raw: String) -> String {
        guard raw.hasPrefix("file://") else { return raw }
        let rest = raw.dropFirst("file://".count)
        guard let slash = rest.firstIndex(of: "/") else { return raw }
        let path = String(rest[slash...])
        return path.removingPercentEncoding ?? path
    }
}

extension KoreVTCoordinateSpace {
    var tag: GhosttyPointTag {
        switch self {
        case .viewport: return GHOSTTY_POINT_TAG_VIEWPORT
        case .screen: return GHOSTTY_POINT_TAG_SCREEN
        case .history: return GHOSTTY_POINT_TAG_HISTORY
        }
    }
}

#endif
